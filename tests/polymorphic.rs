//! Parents that can be of several models: polymorphic associations and delegated types. Runs on
//! every database, see `support::database`.

mod support;

use noolara::prelude::*;
use noolara::record::associations::AnyModel;
use noolara::record::{GlobalId, Migrator};
use noolara::testing::TestClient;
use noolara::{Error, Result};
use serde_json::json;

/// What an entry can be. The entry has what all of them have in common.
#[derive(Polymorphic, Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Entryable {
    Message(Box<Message>),
    Note(Note),
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Entry {
    pub id: Id,
    #[validates(presence)]
    pub author: String,
    pub entryable_type: String,
    pub entryable_id: i64,
    #[belongs_to(polymorphic, touch, dependent = "destroy", nested)]
    pub entryable: BelongsTo<Entryable>,
    #[has_many(as = "commentable", dependent = "destroy")]
    pub comments: HasMany<Comment>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Message {
    pub id: Id,
    #[validates(presence)]
    pub subject: String,
    pub body: Option<String>,
    #[has_one(as = "entryable", touch, dependent = "destroy")]
    pub entry: HasOne<Entry>,
    #[has_many(dependent = "destroy")]
    pub recipients: HasMany<Recipient>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Recipient {
    pub id: Id,
    #[validates(presence)]
    pub email: String,
    pub message_id: i64,
    pub message: BelongsTo<Message>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Note {
    pub id: Id,
    pub text: String,
    #[has_one(as = "entryable")]
    pub entry: HasOne<Entry>,
}

/// Its models have keys of different types, so the column for them holds text.
#[derive(Polymorphic, Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Commentable {
    Entry(Entry),
    Photo(Photo),
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Comment {
    pub id: Id,
    pub body: String,
    pub commentable_type: Option<String>,
    pub commentable_id: Option<String>,
    #[belongs_to(polymorphic, counter_cache, touch = "commented_at", nested(reject_blank))]
    pub commentable: BelongsTo<Commentable>,
    /// The same parent, if it's a photo.
    #[belongs_to(polymorphic, optional, foreign_key = "commentable_id", foreign_type = "commentable_type")]
    pub photo: BelongsTo<Photo>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
#[model(name = "Gallery::Photo")]
pub struct Photo {
    pub id: Id<Uuid>,
    pub caption: String,
    pub comments_count: i64,
    pub commented_at: Option<DateTime<Utc>>,
    #[has_many(as = "commentable", dependent = "destroy")]
    pub comments: HasMany<Comment>,
}

/// Tags for notes and messages, through a model of their own.
#[derive(Polymorphic, Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Taggable {
    Message(Message),
    Note(Note),
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Tagging {
    pub id: Id,
    pub tag_id: i64,
    pub tag: BelongsTo<Tag>,
    pub record_kind: String,
    pub record_id: i64,
    #[belongs_to(polymorphic, foreign_type = "record_kind")]
    pub record: BelongsTo<Taggable>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Tag {
    pub id: Id,
    pub name: String,
    pub taggings: HasMany<Tagging>,
    #[has_many(through = "taggings", source = "record")]
    pub messages: HasMany<Message>,
    #[has_many(through = "taggings", source = "record")]
    pub notes: HasMany<Note>,
    #[has_many(through = "taggings", source = "record")]
    pub photos: HasMany<Photo>,
}

impl Model for Entry {}
impl Model for Message {
    async fn before_destroy(&self, _db: &Db) -> Result<()> {
        if self.subject == "Keep" { Err(Error::msg("This one stays.")) } else { Ok(()) }
    }
}
impl Model for Recipient {}
impl Model for Note {}
impl Model for Comment {}
impl Model for Photo {}
impl Model for Tagging {}
impl Model for Tag {}

struct CreateEntries;
impl Migration for CreateEntries {
    fn version(&self) -> &'static str {
        "1"
    }
    fn name(&self) -> &'static str {
        "CreateEntries"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("entries", |t| {
            t.string("author").not_null();
            t.references("entryable").polymorphic().not_null();
            t.timestamps();
        });
        s.create_table("messages", |t| {
            t.string("subject").not_null();
            t.text("body");
            t.datetime("updated_at").not_null();
        });
        s.create_table("recipients", |t| {
            t.string("email").not_null();
            t.references("message").not_null().foreign_key("messages");
        });
        s.create_table("notes", |t| {
            t.string("text").not_null();
        });
        s.create_table("comments", |t| {
            t.string("body").not_null();
            t.references("commentable").polymorphic().of_type(ColumnType::String(None));
        });
        s.create_table("photos", |t| {
            t.primary_key("id", ColumnType::Uuid);
            t.string("caption").not_null();
            t.bigint("comments_count").not_null().default(0);
            t.datetime("commented_at");
        });
        s.create_table("tags", |t| {
            t.string("name").not_null();
        });
        s.create_table("taggings", |t| {
            t.references("tag").not_null().foreign_key("tags");
            t.string("record_kind").not_null();
            t.bigint("record_id").not_null();
        });
    }
}

async fn entries(test: &str) -> Db {
    let db = support::database(test).await;
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateEntries)];
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    db
}

fn message(subject: &str) -> Message {
    Message { subject: subject.into(), ..Default::default() }
}

fn note(text: &str) -> Note {
    Note { text: text.into(), ..Default::default() }
}

async fn entry(db: &Db, entryable: impl Into<Entryable>) -> Entry {
    Entry::create(db, Entry { author: "Ada".into(), entryable: BelongsTo::of(entryable), ..Default::default() }).await.unwrap()
}

/// What it says, whatever it is.
fn text(entryable: &Entryable) -> &str {
    match entryable {
        Entryable::Message(message) => &message.subject,
        Entryable::Note(note) => &note.text,
    }
}

fn messages_of(error: Error) -> Vec<String> {
    match error {
        Error::RecordInvalid(errors) => errors.full_messages(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn one_of_several_models() {
    let db = entries("p_one").await;
    let mut hello = entry(&db, message("Hello")).await;
    let milk = entry(&db, note("Buy milk")).await;
    assert_eq!((hello.entryable_type.as_str(), hello.entryable_id), ("Message", 1));
    assert_eq!((milk.entryable_type.as_str(), milk.entryable_id), ("Note", 1));
    assert!(!hello.has_changes());

    // Loaded one at a time, and together.
    let loaded = Entry::find(&db, hello.id.unwrap()).await.unwrap();
    assert!(!loaded.entryable.is_loaded());
    assert!(matches!(loaded.entryable(&db).await.unwrap(), Entryable::Message(message) if message.subject == "Hello"));
    let all = Entry::query().includes("entryable").order("id").all(&db).await.unwrap();
    let texts: Vec<&str> = all.iter().map(|entry| text(entry.entryable.required().unwrap())).collect();
    assert_eq!(texts, ["Hello", "Buy milk"]);

    // The enum knows its models by the names that the column has.
    assert_eq!(Entryable::type_names(), ["Message", "Note"]);
    assert_eq!(Commentable::type_names(), ["Entry", "Gallery::Photo"]);
    let found = Entryable::find(&db, "Note", milk.entryable_id).await.unwrap();
    assert_eq!((found.type_name(), found.id_value(), text(&found)), ("Note", Value::Int(1), "Buy milk"));
    for (model, id) in [("Note", 7), ("Entry", 1), ("note", 1), ("", 1)] {
        let missing = Entryable::find(&db, model, id).await.unwrap_err();
        assert!(matches!(missing, Error::RecordNotFound(_)), "{model} {id}: {missing:?}");
    }
    let mut saved: Entryable = note("Buy bread").into();
    saved.save(&db).await.unwrap();
    assert_eq!(Note::count(&db).await.unwrap(), 2);
    saved.destroy(&db).await.unwrap();
    assert_eq!(Note::count(&db).await.unwrap(), 1);

    // From one model to another. The keys may well be the same.
    hello.entryable = BelongsTo::of(Note::find(&db, 1).await.unwrap());
    assert!(hello.has_changes());
    hello.save(&db).await.unwrap();
    let hello = Entry::find(&db, hello.id.unwrap()).await.unwrap();
    assert_eq!((hello.entryable_type.as_str(), hello.entryable_id), ("Note", 1));
    assert_eq!(text(&hello.entryable(&db).await.unwrap()), "Buy milk");

    // What was loaded doesn't count anymore once the columns say something else.
    let mut milk = Entry::query().includes("entryable").find(&db, milk.id.unwrap()).await.unwrap();
    milk.entryable_type = "Message".into();
    assert_eq!(text(&milk.entryable(&db).await.unwrap()), "Hello");

    // Templates and JSON see the record itself.
    let all = Entry::query().includes("entryable").order("id").all(&db).await.unwrap();
    assert_eq!(json!(all[1])["entryable"]["text"], "Buy milk");
}

#[tokio::test]
async fn parents_have_to_exist_and_be_valid() {
    let db = entries("p_valid").await;
    let new = |model: &str, id: i64| Entry { author: "Ada".into(), entryable_type: model.into(), entryable_id: id, ..Default::default() };
    let note = Note::create(&db, note("There")).await.unwrap();
    Entry::create(&db, new("Note", note.id.unwrap())).await.unwrap();
    for (model, id) in [("Note", 99), ("Message", 1), ("Photo", 1), ("", 1), ("", 0)] {
        let error = Entry::create(&db, new(model, id)).await.unwrap_err();
        assert_eq!(messages_of(error), ["Entryable must exist"], "{model:?} {id}");
    }

    // An optional one may be missing, but not be of any model.
    let comment = |model: Option<&str>, id: Option<&str>| Comment {
        commentable_type: model.map(String::from),
        commentable_id: id.map(String::from),
        ..Default::default()
    };
    let without = Comment::create(&db, comment(None, None)).await.unwrap();
    assert!(without.commentable(&db).await.unwrap().is_none() && without.photo(&db).await.unwrap().is_none());
    let error = Comment::create(&db, comment(Some("Note"), Some("1"))).await.unwrap_err();
    assert_eq!(messages_of(error), ["Commentable type is not included in the list"]);
    // Somebody else has written it, or there was such a model once.
    without.clone().update_columns(&db, &[("commentable_type", "Video".into()), ("commentable_id", "1".into())]).await.unwrap();
    let video = Comment::find(&db, without.id.unwrap()).await.unwrap();
    let error = video.commentable(&db).await.unwrap_err().to_string();
    assert_eq!(error, r#"the `commentable` of a Comment is a "Video", but it can only be one of these: Entry, Gallery::Photo"#);
    assert_eq!(Comment::query().includes("commentable").all(&db).await.unwrap_err().to_string(), error);
    assert!(video.photo(&db).await.unwrap().is_none());

    // A new parent is saved with the record, so it has to be valid. Nothing is saved if it isn't.
    let mut entry = Entry { entryable: BelongsTo::of(message("")), ..Default::default() };
    let errors = entry.validate_record(&db).await.unwrap();
    assert_eq!(errors.attributes(), ["author", "entryable.subject"]);
    assert_eq!(errors.full_messages(), ["Author can't be blank", "Entryable subject can't be blank"]);
    assert!(entry.save(&db).await.is_err());
    let recipient = Recipient { email: "bob@example.com".into(), message: message("").into(), ..Default::default() };
    assert_eq!(messages_of(Recipient::create(&db, recipient).await.unwrap_err()), ["Message subject can't be blank"]);
    assert_eq!((Message::count(&db).await.unwrap(), Entry::count(&db).await.unwrap()), (0, 1));
}

#[tokio::test]
async fn associations_of_only_some_of_the_models() {
    let db = entries("p_nested").await;
    let mut hello = message("Hello");
    hello.recipients.push(Recipient { email: "bob@example.com".into(), ..Default::default() });
    let hello = entry(&db, hello).await;
    let milk = entry(&db, note("Buy milk")).await;
    let photo = Photo::create(&db, Photo { caption: "Sea".into(), ..Default::default() }).await.unwrap();
    for body in ["One", "Two"] {
        photo.comments().create(&db, Comment { body: body.into(), ..Default::default() }).await.unwrap();
        milk.comments().create(&db, Comment { body: body.to_uppercase(), ..Default::default() }).await.unwrap();
    }

    // Messages have recipients, notes don't. Nobody has readers.
    let all = Entry::query().includes("entryable.recipients, comments").order("id").all(&db).await.unwrap();
    let Entryable::Message(loaded) = all[0].entryable.required().unwrap() else { panic!("{:?}", all[0]) };
    assert_eq!(loaded.recipients.get().unwrap()[0].email, "bob@example.com");
    assert_eq!((all[0].comments.get().unwrap().len(), all[1].comments.get().unwrap().len()), (0, 2));
    let error = Entry::query().includes("entryable.readers").all(&db).await.unwrap_err().to_string();
    assert_eq!(error, "none of these has an association `readers` to load: Message, Note");

    // The keys are text in the column, and numbers or UUIDs in the models.
    let path = "commentable.comments, commentable.entryable.recipients, photo";
    let comments = Comment::query().includes(path).order("id").all(&db).await.unwrap();
    let parents: Vec<String> = comments
        .iter()
        .map(|comment| match comment.commentable.required().unwrap() {
            Commentable::Entry(entry) => format!("{} {}", text(entry.entryable.required().unwrap()), entry.comments.get().unwrap().len()),
            Commentable::Photo(photo) => format!("{} {}", photo.caption, photo.comments.get().unwrap().len()),
        })
        .collect();
    assert_eq!(parents, ["Sea 2", "Buy milk 2", "Sea 2", "Buy milk 2"]);
    assert_eq!(comments[0].photo.required().unwrap().caption, "Sea");
    assert!(comments[1].photo.get().unwrap().is_none());

    // Many of them share a few parents.
    for i in 0..30 {
        let parent = if i % 3 == 0 { &hello } else { &milk };
        parent.comments().create(&db, Comment { body: i.to_string(), ..Default::default() }).await.unwrap();
    }
    let comments = Comment::query().includes("commentable").all(&db).await.unwrap();
    for comment in &comments {
        let parent = comment.commentable.required().unwrap();
        assert_eq!(Some(parent.type_name()), comment.commentable_type.as_deref());
        assert_eq!(Some(parent.id_value().to_string()), comment.commentable_id);
    }
    assert_eq!(comments.len(), 34);
}

#[tokio::test]
async fn counters_and_touching() {
    let db = entries("p_touch").await;
    let entry = entry(&db, message("Hello")).await;
    let sea = Photo::create(&db, Photo { caption: "Sea".into(), ..Default::default() }).await.unwrap();
    let count = async || {
        let photo = Photo::find(&db, sea.id.unwrap()).await.unwrap();
        (photo.comments_count, photo.commented_at.is_some())
    };

    // Entries don't count their comments, photos do.
    let mut comment = Comment { body: "Nice".into(), commentable: Commentable::from(entry.clone()).into(), ..Default::default() };
    comment.save(&db).await.unwrap();
    assert_eq!(count().await, (0, false));
    comment.commentable = Commentable::from(sea.clone()).into();
    comment.save(&db).await.unwrap();
    assert_eq!((count().await, comment.commentable_type.as_deref()), ((1, true), Some("Gallery::Photo")));
    Photo::query().update_all(&db, &[("comments_count", 5.into())]).await.unwrap();
    Photo::reset_counters(&db, sea.id.unwrap(), &["comments"]).await.unwrap();
    assert_eq!(count().await, (1, true));
    comment.commentable = Commentable::from(entry.clone()).into();
    comment.save(&db).await.unwrap();
    assert_eq!(count().await, (0, true));
    comment.destroy(&db).await.unwrap();

    // An entry touches its message and the message its entry, but it comes to an end.
    let long_ago = now() - 5.days();
    let age = async || {
        Entry::query().update_all(&db, &[("updated_at", long_ago.into())]).await.unwrap();
        Message::query().update_all(&db, &[("updated_at", long_ago.into())]).await.unwrap();
    };
    let are_new = async || {
        let is_new = |time: DateTime<Utc>| time > long_ago + 1.days();
        (is_new(Entry::first_record(&db).await), is_new(Message::first_record(&db).await))
    };
    age().await;
    let mut message = Message::find(&db, entry.entryable_id).await.unwrap();
    message.save(&db).await.unwrap();
    assert_eq!(are_new().await, (false, false));
    message.body = Some("How are you?".into());
    message.save(&db).await.unwrap();
    assert_eq!(are_new().await, (true, true));
    age().await;
    message.touch(&db).await.unwrap();
    assert_eq!(are_new().await, (true, true));
    age().await;
    let mut entry = Entry::find(&db, entry.id.unwrap()).await.unwrap();
    entry.author = "Grace".into();
    entry.save(&db).await.unwrap();
    assert_eq!(are_new().await, (true, true));
}

/// When a record was changed for the last time.
trait FirstRecord: Record {
    fn first_record(db: &Db) -> impl Future<Output = DateTime<Utc>> + Send {
        async move {
            let time = Self::query().order("id").first(db).await.unwrap().unwrap().attribute("updated_at").unwrap();
            DateTime::<Utc>::from_value(time).unwrap()
        }
    }
}
impl FirstRecord for Entry {}
impl FirstRecord for Message {}

#[tokio::test]
async fn going_away_together() {
    let db = entries("p_gone").await;
    let counts = async || {
        (Entry::count(&db).await.unwrap(), Message::count(&db).await.unwrap(), Note::count(&db).await.unwrap(), {
            Recipient::count(&db).await.unwrap()
        })
    };
    let mut hello = message("Hello");
    hello.recipients.push(Recipient { email: "bob@example.com".into(), ..Default::default() });
    let hello = entry(&db, hello).await;
    let milk = entry(&db, note("Buy milk")).await;
    assert_eq!(counts().await, (2, 1, 1, 1));

    // The entry takes the message along, which wants to do the same.
    hello.destroy(&db).await.unwrap();
    assert_eq!(counts().await, (1, 0, 1, 0));
    // The other way round, for a model that lets go of its entry first, and for one that doesn't.
    let hello = entry(&db, message("Hello again")).await;
    let Entryable::Message(message_of) = hello.entryable(&db).await.unwrap() else { panic!("{hello:?}") };
    message_of.destroy(&db).await.unwrap();
    assert_eq!(counts().await, (1, 0, 1, 0));
    Entry::find(&db, milk.id.unwrap()).await.unwrap().destroy(&db).await.unwrap();
    assert_eq!(counts().await, (0, 0, 0, 0));

    // If one of them refuses, all of them stay.
    let kept = entry(&db, message("Keep")).await;
    let error = kept.destroy(&db).await.unwrap_err();
    assert!(matches!(&error, Error::RecordNotDestroyed(reason) if reason == "This one stays."), "{error:?}");
    assert_eq!(counts().await, (1, 1, 0, 0));
    assert!(kept.is_persisted());
    // Without a parent there is nothing to take along.
    Message::query().delete_all(&db).await.unwrap();
    Entry::find(&db, kept.id.unwrap()).await.unwrap().destroy(&db).await.unwrap();
    assert_eq!(counts().await, (0, 0, 0, 0));
}

#[tokio::test]
async fn nested_attributes_for_the_type() {
    let db = entries("p_params").await;
    let assign = |entry: &mut Entry, params: serde_json::Value| entry.assign(&Params::from_value(params));
    let mut entry = Entry::default();
    // The type may come after the attributes.
    let params = json!({ "entryable_attributes": { "subject": " ", "body": "?" }, "entryable_type": "Message", "author": "Ada" });
    assign(&mut entry, params).unwrap();
    assert_eq!(messages_of(entry.save(&db).await.unwrap_err()), ["Entryable subject can't be blank"]);
    // The visitor tries again, with the same record or, as usual, with a new one.
    assign(&mut entry, json!({ "entryable_attributes": { "subject": "Hello" } })).unwrap();
    entry.save(&db).await.unwrap();
    let Entryable::Message(message) = entry.entryable(&db).await.unwrap() else { panic!("{entry:?}") };
    assert_eq!((message.subject.as_str(), message.body.as_deref()), ("Hello", Some("?")));

    // The parent that is loaded gets changed, together with its own associations.
    let mut entry = Entry::query().includes("entryable").find(&db, entry.id.unwrap()).await.unwrap();
    let id = entry.entryable_id.to_string();
    assign(&mut entry, json!({ "entryable_attributes": { "id": id, "subject": "" } })).unwrap();
    assert!(entry.has_changes());
    assert_eq!(messages_of(entry.save(&db).await.unwrap_err()), ["Entryable subject can't be blank"]);
    assign(&mut entry, json!({ "entryable_attributes": { "subject": "Bye" } })).unwrap();
    entry.save(&db).await.unwrap();
    assert!(!entry.has_changes());
    assert_eq!(Message::query().pluck::<String>(&db, "subject").await.unwrap(), ["Bye"]);

    // It has to be loaded, and to be this one.
    let mut unloaded = Entry::find(&db, entry.id.unwrap()).await.unwrap();
    let error = assign(&mut unloaded, json!({ "entryable_attributes": { "subject": "Lost" } })).unwrap_err();
    assert!(matches!(&error, Error::RecordNotFound(_)) && error.to_string().contains("records that are loaded"), "{error}");
    let other = json!({ "entryable_attributes": { "id": "99", "subject": "Not this one" } });
    assert!(matches!(assign(&mut entry, other), Err(Error::RecordNotFound(_))));

    // Another type is another record.
    assign(&mut entry, json!({ "entryable_type": "Note", "entryable_attributes": { "text": "Now a note" } })).unwrap();
    entry.save(&db).await.unwrap();
    assert_eq!((entry.entryable_type.as_str(), text(entry.entryable.required().unwrap())), ("Note", "Now a note"));

    // Without a type nobody knows what to make, and blank attributes are none.
    for (kind, errors) in [("", ["Entryable must exist"]), ("Photo", ["Entryable must exist"])] {
        let mut entry = Entry::default();
        assign(&mut entry, json!({ "author": "Ada", "entryable_type": kind, "entryable_attributes": { "text": "?" } })).unwrap();
        assert_eq!(messages_of(entry.save(&db).await.unwrap_err()), errors, "{kind}");
    }
    let mut comment = Comment { body: "Nice".into(), ..Default::default() };
    let mut assign = |caption: &str| {
        let params = json!({ "commentable_type": "Gallery::Photo", "commentable_attributes": { "caption": caption } });
        comment.assign(&Params::from_value(params)).unwrap();
        comment.commentable.is_loaded()
    };
    assert!(!assign(" ") && assign("Sea"));
    comment.save(&db).await.unwrap();
    assert_eq!(Photo::query().pluck::<String>(&db, "caption").await.unwrap(), ["Sea"]);
}

#[tokio::test]
async fn collections_of_one_of_the_models() {
    let db = entries("p_through").await;
    let tag = Tag::create(&db, Tag { name: "home".into(), ..Default::default() }).await.unwrap();
    let mut milk = Note::create(&db, note("Buy milk")).await.unwrap();
    let hello = Message::create(&db, message("Hello")).await.unwrap();
    assert_eq!((milk.id.unwrap(), hello.id.unwrap()), (1, 1));

    // Both have the key 1, but only the note has the tag.
    tag.notes().add(&db, &mut milk).await.unwrap();
    let tagging = Tagging::query().includes("record, tag").first_or_err(&db).await.unwrap();
    assert!(matches!(tagging.record.required().unwrap(), Taggable::Note(note) if note.text == "Buy milk"));
    assert_eq!((tagging.record_kind.as_str(), tagging.record_id), ("Note", 1));
    assert_eq!((tag.notes().count(&db).await.unwrap(), tag.messages().count(&db).await.unwrap()), (1, 0));
    tag.messages().add(&db, &mut hello.clone()).await.unwrap();
    let loaded = Tag::query().includes("notes, messages").first_or_err(&db).await.unwrap();
    assert_eq!((loaded.notes.get().unwrap()[0].text.as_str(), loaded.messages.get().unwrap()[0].subject.as_str()), ("Buy milk", "Hello"));
    let tags = Tag::query().joins("notes").where_eq("notes.text", "Buy milk");
    assert_eq!(tags.count(&db).await.unwrap(), 1);
    tag.notes().remove(&db, &mut milk).await.unwrap();
    assert_eq!((tag.notes().count(&db).await.unwrap(), tag.messages().count(&db).await.unwrap()), (0, 1));

    let error = tag.photos().all(&db).await.unwrap_err().to_string();
    assert_eq!(error, "`record` of Tagging is never a Gallery::Photo");
}

#[tokio::test]
async fn queries_about_parents() {
    let db = entries("p_queries").await;
    let hello = entry(&db, message("Hello")).await;
    let milk = entry(&db, note("Buy milk")).await;
    let sea = Photo::create(&db, Photo { caption: "Sea".into(), ..Default::default() }).await.unwrap();
    for (parent, body) in [(Commentable::from(milk.clone()), "Me too"), (sea.clone().into(), "Nice"), (sea.clone().into(), "Blue")] {
        Comment::create(&db, Comment { body: body.into(), commentable: parent.into(), ..Default::default() }).await.unwrap();
    }
    let bodies = async |query: Query<Comment>| query.order("id").pluck::<String>(&db, "body").await.unwrap();

    assert_eq!(bodies(Comment::query().where_record("commentable", &sea)).await, ["Nice", "Blue"]);
    assert_eq!(bodies(Comment::query().where_record("commentable", &milk)).await, ["Me too"]);
    assert_eq!(bodies(Comment::query().where_record("commentable", &Commentable::from(hello.clone()))).await, [""; 0]);
    assert_eq!(bodies(Comment::query().where_record("photo", &sea)).await, ["Nice", "Blue"]);
    assert_eq!(bodies(Comment::query().where_record("commentable", &Photo::default())).await, [""; 0]);
    let first = Message::find(&db, 1).await.unwrap();
    assert_eq!(Entry::query().where_record("entryable", &first).count(&db).await.unwrap(), 1);
    let error = Comment::query().where_record("commentable", &first).all(&db).await.unwrap_err().to_string();
    assert_eq!(error, "`commentable` of Comment is never a Message");
    let error = Entry::query().where_record("comments", &first).all(&db).await.unwrap_err().to_string();
    assert_eq!(error, "there is no `belongs_to` with the name `comments` on `entries`");
    // What such a query finds or makes belongs to the record.
    let new = Comment { body: "New".into(), ..Default::default() };
    let made = Comment::query().where_record("commentable", &sea).where_eq("body", "New").first_or_create(&db, new).await.unwrap();
    assert!(matches!(made.commentable(&db).await.unwrap(), Some(Commentable::Photo(photo)) if photo.id == sea.id));

    // In a join, the keys of photos and entries have to become texts.
    assert_eq!(bodies(Comment::query().joins("photo").where_eq("photos.caption", "Sea")).await, ["Nice", "Blue", "New"]);
    assert_eq!(bodies(Comment::query().where_missing("photo")).await, ["Me too"]);
    let talked_about = Entry::query().joins("comments").where_eq("comments.body", "Me too");
    assert_eq!(talked_about.ids(&db).await.unwrap(), [milk.id.unwrap()]);
    assert_eq!(Entry::query().where_missing("comments").ids(&db).await.unwrap(), [hello.id.unwrap()]);

    // Databases can't keep such references right, so it's good to know which ones lead nowhere.
    assert_eq!(bodies(Comment::query().where_missing("commentable")).await, [""; 0]);
    let lost = Comment { body: "Lost".into(), ..Default::default() };
    Comment::create(&db, lost)
        .await
        .unwrap()
        .update_columns(&db, &[("commentable_type", "Entry".into()), ("commentable_id", "99".into())])
        .await
        .unwrap();
    assert_eq!(bodies(Comment::query().where_missing("commentable")).await, ["Lost"]);
    assert_eq!(Entry::query().where_missing("entryable").count(&db).await.unwrap(), 0);
    Note::query().delete_all(&db).await.unwrap();
    assert_eq!(Entry::query().where_missing("entryable").ids(&db).await.unwrap(), [milk.id.unwrap()]);
    assert_eq!(Entry::query().where_associated("entryable").ids(&db).await.unwrap(), [hello.id.unwrap()]);

    // There is no table to join, unless the model is known.
    let error = Entry::query().joins("entryable").all(&db).await.unwrap_err().to_string();
    assert_eq!(error, "`entryable` of Entry can be of several models, so there is no table to join: Message, Note");

    // Global ids lead to any of them.
    let id: GlobalId = format!("gid://app/Gallery::Photo/{}", sea.id).parse().unwrap();
    assert!(matches!(id.find::<Commentable>(&db).await.unwrap(), Some(Commentable::Photo(photo)) if photo.caption == "Sea"));
    assert!(id.find::<Entryable>(&db).await.unwrap().is_none() && id.find::<Photo>(&db).await.unwrap().is_some());
}

/// The entry with what it is.
async fn entry_of(c: &Context) -> Result<Entry> {
    Entry::query().includes("entryable").find(c.db()?, c.id()?).await
}

async fn save_entry(c: Context, mut entry: Entry) -> Result<Response> {
    let permitted = ["author", "entryable_type", "entryable_attributes[id]", "entryable_attributes[subject]", "entryable_attributes[text]"];
    match entry.update(c.db()?, &c.params().expect("entry", &permitted)?).await {
        Ok(()) => Ok(c.redirect_to(format!("/entries/{}", entry.id))),
        Err(Error::RecordInvalid(errors)) => c.render_status(422, "form", context! { entry, errors }),
        Err(e) => Err(e),
    }
}

/// One form for an entry of any type, with the fields that the type has.
#[tokio::test]
async fn forms() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::defaults(Environment::Test);
    config.root = dir.path().to_path_buf();
    config.security.expose_detailed_errors = true;
    std::fs::create_dir_all(dir.path().join("app/views")).unwrap();
    let template = "{% call(f) form_with(model=entry, url='/entries') %}{{ f.hidden_field('entryable_type') }}{{ f.text_field('author') }}\
                    {% call(e) f.fields_for('entryable') %}{% if entry.entryable.text is defined %}{{ e.text_area('text') }}\
                    {% else %}{{ e.label('subject') }}{{ e.text_field('subject') }}{{ e.error_for('subject') }}{% endif %}{% endcall %}{% endcall %}";
    std::fs::write(dir.path().join("app/views/form.html"), template).unwrap();
    let app = Application::with_config(config).database(entries("p_forms").await).routes(|r| {
        r.get("/entries/new", |c: Context| async move {
            let entryable: Entryable = if c.param("type").as_deref() == Some("Note") { note("").into() } else { message("").into() };
            c.render("form", context! { entry => Entry { entryable: entryable.into(), ..Default::default() } })
        });
        r.get("/entries/:id/edit", |c: Context| async move { c.render("form", context! { entry => entry_of(&c).await? }) });
        r.post("/entries", |c: Context| save_entry(c, Entry::default()));
        r.patch("/entries/:id", |c: Context| async move {
            let entry = entry_of(&c).await?;
            save_entry(c, entry).await
        });
    });
    let site = TestClient::build(app).await.unwrap();
    let kind = |name: &str| format!(r#"name="entry[entryable_type]" id="entry_entryable_type" value="{name}""#);

    let form = site.get("/entries/new").await.assert_ok().assert_contains(&kind("Message"));
    form.assert_contains(r#"<input type="text" name="entry[entryable_attributes][subject]" id="entry_entryable_attributes_subject""#)
        .assert_not_contains("[id]");
    let form = site.get("/entries/new?type=Note").await.assert_ok().assert_contains(&kind("Note"));
    form.assert_contains(r#"<textarea name="entry[entryable_attributes][text]""#).assert_not_contains("subject");

    let fields = |subject: &'static str| {
        [("entry[author]", "Ada"), ("entry[entryable_type]", "Message"), ("entry[entryable_attributes][subject]", subject)]
    };
    let again = site.post_form("/entries", &fields(" ")).await.assert_status(422);
    again
        .assert_contains(&kind("Message"))
        .assert_contains(r#"value="Ada""#)
        .assert_contains(r#"<span class="error">Subject can&#39;t be blank</span>"#);
    site.post_form("/entries", &fields("Hello")).await.assert_redirected_to("/entries/1");

    let form = site.get("/entries/1/edit").await.assert_ok().assert_contains(r#"value="Hello""#);
    form.assert_contains(r#"<input type="hidden" name="entry[entryable_attributes][id]" id="entry_entryable_attributes_id" value="1""#);
    let changes = [("entry[entryable_attributes][id]", "1"), ("entry[entryable_attributes][subject]", "Bye")];
    site.patch_form("/entries/1", &changes).await.assert_redirected_to("/entries/1");
    assert_eq!(Message::query().pluck::<String>(site.db(), "subject").await.unwrap(), ["Bye"]);
    // Nobody can get at another message this way.
    site.patch_form("/entries/1", &[("entry[entryable_attributes][id]", "2")]).await.assert_status(404);
    // Nor can they make one of something that entries can't be.
    let photo = [("entry[author]", "Ada"), ("entry[entryable_type]", "Gallery::Photo"), ("entry[entryable_attributes][text]", "?")];
    site.post_form("/entries", &photo).await.assert_status(422);
}

/// Something that works for models and enums alike.
fn kinds<T: AnyModel>(_: &T) -> usize {
    T::MODELS.len()
}

#[test]
fn enums_of_models() {
    let entryable: Entryable = message("Hello").into();
    assert_eq!((kinds(&entryable), kinds(&message("Hello"))), (2, 1));
    let copy = entryable.clone();
    assert!(matches!(&copy, Entryable::Message(message) if message.subject == "Hello"));
    use noolara::controller::CacheKey;
    assert_eq!(copy.to_cache_key(), "messages/new");
}
