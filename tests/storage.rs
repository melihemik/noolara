//! Files that belong to records, on every database.

mod support;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Duration;
use md5::{Digest, Md5};
use noolara::config::{Config, Environment, Serve, ServiceConfig, StoragePaths};
use noolara::http::Body;
use noolara::prelude::*;
use noolara::record::Query;
use noolara::storage::{
    Access, AnalyzeJob, Analyzer, AttachedField, Destination, FileInfo, Memory, Metadata, PurgeJob, PurgeUnattachedJob, Service,
};
use noolara::support::time::now;
use noolara::testing::TestClient;
use serde_json::json;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct User {
    id: Id,
    #[validates(presence)]
    name: String,
    #[validates(content_type(in = ["image/*", "application/pdf"]), size(min = 10, max = "2 KB"))]
    avatar: HasOneAttached,
    #[validates(length(max = 3))]
    #[has_many_attached(dependent = "purge")]
    documents: HasManyAttached,
    #[has_one_attached(service = "archive", dependent = "none")]
    contract: HasOneAttached,
    lock_version: i64,
    created_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
}
impl Model for User {
    async fn after_save(&mut self, _: &Db) -> noolara::Result<()> {
        if self.name == "Trouble" { Err(Error::msg("no")) } else { Ok(()) }
    }
}

/// Has to have a file.
#[derive(Model, Debug, Clone, Default, Serialize)]
struct Badge {
    id: Id,
    #[validates(presence)]
    image: HasOneAttached,
}
impl Model for Badge {}

struct CreateTables;
impl Migration for CreateTables {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn name(&self) -> &'static str {
        "CreateTables"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("users", |t| {
            t.string("name").not_null();
            t.bigint("lock_version").not_null().default(0);
            t.timestamps();
        });
        s.create_table("badges", |_| {});
        s.create_table("albums", |_| {});
    }
}

/// An app whose files are in memory.
struct Site {
    app: App,
    client: TestClient,
    files: Arc<Memory>,
    archive: Arc<Memory>,
    dir: TempDir,
}

fn config(dir: &TempDir) -> Config {
    let mut config = Config::defaults(Environment::Test);
    config.root = dir.path().to_path_buf();
    config.database.url = String::new();
    config.storage.service = "files".into();
    config.storage.paths = StoragePaths::none();
    config.views.reload = true;
    config
}

impl Site {
    async fn new(test: &str) -> Site {
        Self::with(test, |app| app).await
    }

    async fn with(test: &str, change: impl FnOnce(Application) -> Application) -> Site {
        let db = support::database(&format!("storage_{test}")).await;
        let (files, archive) = (Arc::new(Memory::default()), Arc::new(Memory::default()));
        let dir = tempfile::tempdir().unwrap();
        let app = Application::with_config(config(&dir))
            .database(db)
            .migrations(vec![Box::new(CreateTables)])
            .storage_service("files", files.clone())
            .storage_service("archive", archive.clone())
            .routes(routes);
        let app = change(app).build().await.unwrap();
        app.migrate().await.unwrap();
        Site { client: TestClient::new(app.clone()), app, files, archive, dir }
    }

    fn db(&self) -> &Db {
        self.app.db().unwrap()
    }

    /// Do what is waiting, and tell which of these files are still there.
    async fn left<const N: usize>(&self, blobs: [&Blob; N]) -> [bool; N] {
        self.app.jobs().perform_enqueued().await.unwrap();
        let mut left = [false; N];
        for (blob, left) in blobs.iter().zip(&mut left) {
            *left = Blob::exists(self.db(), blob.id.unwrap()).await.unwrap();
            let service = if blob.service_name == "archive" { &self.archive } else { &self.files };
            assert_eq!(service.exists(&blob.key).await.unwrap(), *left, "the file of {}", blob.filename);
        }
        left
    }

    async fn count(&self, table: &str) -> i64 {
        Query::<()>::table(table).count(self.db()).await.unwrap()
    }
}

/// A PNG as far as it says how large the image is.
fn png(width: u32, height: u32) -> Vec<u8> {
    let start: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
    [start, &width.to_be_bytes(), &height.to_be_bytes(), &[8, 6, 0, 0, 0, 0, 0, 0, 0]].concat()
}

fn photo(name: &str) -> UploadedFile {
    UploadedFile::new(name, "image/png", png(20, 10))
}

fn text(name: &str) -> Attachable {
    Attachable::new(name, format!("This is {name}"))
}

fn names(files: &[Attachment]) -> Vec<&str> {
    files.iter().map(|file| file.filename.as_str()).collect()
}

async fn ada(site: &Site) -> User {
    User::create(site.db(), User { name: "Ada".into(), ..Default::default() }).await.unwrap()
}

#[tokio::test]
async fn one_file() {
    let site = Site::new("one_file").await;
    let db = site.db();
    let mut user = User { name: "Ada".into(), avatar: photo("ada.png").into(), ..Default::default() };
    assert!(user.avatar.has_changes() && user.has_changes());
    user.save(db).await.unwrap();
    assert!(!user.has_changes());

    let first = user.avatar.required().unwrap().clone();
    assert!(first.id.is_some() && first.is_image());
    assert_eq!((first.filename.as_str(), first.content_type.as_str(), first.byte_size), ("ada.png", "image/png", 33));
    assert_eq!((first.width(), first.height()), (Some(20), Some(10)));
    assert_eq!((first.service_name.as_str(), first.key.len()), ("files", 28));
    let (file, runtime) = (first.clone(), tokio::runtime::Handle::current());
    let elsewhere = tokio::task::spawn_blocking(move || runtime.block_on(file.download()).unwrap_err().to_string());
    assert!(elsewhere.await.unwrap().contains("app.scope"));
    assert_eq!(site.app.scope(first.download()).await.unwrap(), png(20, 10));
    assert_eq!(site.app.storage().download(&first).await.unwrap(), png(20, 10));

    // Loaded with the record, or later.
    let mut user = User::find(db, user.id.unwrap()).await.unwrap();
    assert!(user.avatar.is_unloaded() && user.avatar.get().is_err());
    assert_eq!(user.avatar(db).await.unwrap().as_ref(), Some(&first));
    user.load(db, "avatar").await.unwrap();
    assert_eq!(user.avatar.get().unwrap(), Some(&first));
    let users = User::query().includes("avatar").all(db).await.unwrap();
    assert_eq!(users[0].avatar.get().unwrap(), Some(&first));

    // Another one takes its place, and only that changes the record, too.
    let before = user.clone();
    user.avatar.attach(photo("lovelace.png"));
    user.save(db).await.unwrap();
    assert!(user.updated_at > before.updated_at && user.lock_version == before.lock_version + 1);
    let second = user.avatar.required().unwrap().clone();
    assert_eq!(second.filename, "lovelace.png");
    assert_eq!(site.app.jobs().enqueued_of::<PurgeJob>().len(), 1);
    assert_eq!(site.left([&first, &second]).await, [false, true]);

    // Without the record being loaded first.
    let mut user = User::find(db, user.id.unwrap()).await.unwrap();
    user.avatar.attach(photo("third.png"));
    assert_eq!(user.avatar(db).await.unwrap().unwrap().filename, "third.png");
    user.save(db).await.unwrap();
    assert_eq!(site.left([&second, user.avatar.required().unwrap()]).await, [false, true]);

    let mut user = User::find(db, user.id.unwrap()).await.unwrap();
    user.avatar.remove();
    user.save(db).await.unwrap();
    assert_eq!((user.avatar.get().unwrap(), user.avatar(db).await.unwrap()), (None, None));
    site.left([]).await;
    assert_eq!((site.count("active_storage_blobs").await, site.count("active_storage_attachments").await), (0, 0));
    user.save(db).await.unwrap();
}

#[tokio::test]
async fn many_files() {
    let site = Site::new("many_files").await;
    let db = site.db();
    let mut user = ada(&site).await;
    user.documents.extend([text("1.txt"), text("2.txt")]);
    user.save(db).await.unwrap();
    assert_eq!(names(user.documents.get().unwrap()), ["1.txt", "2.txt"]);

    // More are added, whether the others are loaded or not.
    let mut user = User::find(db, user.id.unwrap()).await.unwrap();
    assert!(user.documents.get().is_err());
    user.documents.attach(text("3.txt"));
    user.save(db).await.unwrap();
    assert_eq!(names(&user.documents(db).await.unwrap()), ["1.txt", "2.txt", "3.txt"]);
    let mut user = User::query().includes("documents").find(db, user.id.unwrap()).await.unwrap();
    let all = user.documents.get().unwrap().to_vec();
    assert_eq!(names(&all), ["1.txt", "2.txt", "3.txt"]);

    user.documents.attach(text("4.txt"));
    let error = user.save(db).await.unwrap_err();
    assert_eq!(error.to_string(), "Validation failed: Documents must be no more than 3");
    user.documents.remove(all[1].id.unwrap());
    user.save(db).await.unwrap();
    assert_eq!(names(user.documents.get().unwrap()), ["1.txt", "3.txt", "4.txt"]);
    assert_eq!(names(&user.documents(db).await.unwrap()), ["1.txt", "3.txt", "4.txt"]);
    // These are deleted at once.
    assert!(site.app.jobs().enqueued().is_empty());
    assert_eq!(site.left([&all[0], &all[1]]).await, [true, false]);

    // Exactly these.
    user.documents.set([Attachable::from(&all[2]), text("5.txt")]);
    user.save(db).await.unwrap();
    assert_eq!(names(&user.documents(db).await.unwrap()), ["3.txt", "5.txt"]);
    assert_eq!(site.left([&all[0], &all[2]]).await, [false, true]);
    let mut user = User::find(db, user.id.unwrap()).await.unwrap();
    user.documents.clear();
    user.save(db).await.unwrap();
    assert_eq!(user.documents.get().unwrap(), []);
    assert_eq!((site.count("active_storage_blobs").await, site.count("active_storage_attachments").await), (0, 0));

    // The files of many records at once.
    for number in 1..=3 {
        let documents = (0..number).map(|n| text(&format!("{number}-{n}.txt"))).collect();
        let avatar = (number == 2).then(|| photo("two.png")).into();
        User::create(db, User { name: format!("User {number}"), documents, avatar, ..Default::default() }).await.unwrap();
    }
    let users = User::query().includes("documents").includes("avatar").order("id").all(db).await.unwrap();
    let found: Vec<_> = users.iter().map(|user| (user.documents.get().unwrap().len(), user.avatar.get().unwrap().is_some())).collect();
    assert_eq!(found, [(0, false), (1, false), (2, true), (3, false)]);
    assert_eq!(names(users[3].documents.get().unwrap()), ["3-0.txt", "3-1.txt", "3-2.txt"]);
    let error = User::query().includes("avatars").all(db).await.unwrap_err().to_string();
    assert_eq!(error, "User has no association `avatars`; it has: avatar, documents, contract");
}

#[tokio::test]
async fn fields_that_are_copied() {
    let site = Site::new("copied").await;
    let db = site.db();
    let mut ada = User { name: "Ada".into(), avatar: photo("ada.png").into(), ..Default::default() };
    ada.documents.extend([text("a.txt"), text("b.txt")]);
    ada.save(db).await.unwrap();
    let mut bob = User { name: "Bob".into(), avatar: ada.avatar.clone(), ..Default::default() };
    bob.save(db).await.unwrap();
    assert!(!bob.has_changes() && bob.avatar.required().unwrap().id != ada.avatar.required().unwrap().id);
    assert_eq!((site.count("active_storage_attachments").await, site.count("active_storage_blobs").await), (4, 3));

    // They take the place of what is there.
    let mut eve = User { name: "Eve".into(), avatar: photo("eve.png").into(), ..Default::default() };
    eve.documents.attach(text("c.txt"));
    eve.save(db).await.unwrap();
    let old = eve.avatar.required().unwrap().blob().clone();
    let mut eve = User::find(db, eve.id.unwrap()).await.unwrap();
    (eve.avatar, eve.documents) = (ada.avatar.clone(), ada.documents.clone());
    assert!(eve.has_changes());
    eve.save(db).await.unwrap();
    let eve = User::query().includes("avatar, documents").find(db, eve.id.unwrap()).await.unwrap();
    assert_eq!(
        (eve.avatar.required().unwrap().filename.as_str(), names(eve.documents.get().unwrap())),
        ("ada.png", vec!["a.txt", "b.txt"])
    );
    assert_eq!(site.left([&old, ada.avatar.required().unwrap()]).await, [false, true]);

    // Saving a record with its own files changes nothing.
    let mut again = eve.clone();
    again.avatar = eve.avatar.clone();
    assert!(!again.has_changes());
}

#[tokio::test]
async fn what_is_checked() {
    let site = Site::new("checks").await;
    let db = site.db();
    let problems = async |file: Attachable| {
        let mut user = User { name: "Ada".into(), avatar: file.into(), ..Default::default() };
        user.validate_record(db).await.unwrap().full_messages().join(", ")
    };
    assert_eq!(problems(photo("a.png").into()).await, "");
    assert_eq!(problems(Attachable::new("invoice.pdf", "%PDF-1.7 ...")).await, "");
    assert_eq!(problems(text("a.txt")).await, "Avatar has the wrong type (possible are: image/*, application/pdf)");
    // The content decides, not what somebody says about it.
    let disguised = UploadedFile::new("photo.png", "image/png", "<html><script>alert(1)</script></html>");
    assert_eq!(problems(disguised.into()).await, "Avatar has the wrong type (possible are: image/*, application/pdf)");
    let large = [png(20, 10), vec![0; 3000]].concat();
    assert_eq!(problems(Attachable::new("large.png", large)).await, "Avatar is too large (maximum is 2 KB)");
    assert_eq!(problems(Attachable::new("small.gif", "GIF89a")).await, "Avatar is too small (minimum is 10 Bytes)");
    let gone = Attachable::from_signed_id("nonsense");
    assert_eq!(problems(gone).await, "Avatar is invalid");

    // Stored files only count for some validations, and then they are loaded.
    let mut badge = Badge::default();
    assert_eq!(badge.save(db).await.unwrap_err().to_string(), "Validation failed: Image can't be blank");
    badge.image.attach(photo("badge.png"));
    badge.save(db).await.unwrap();
    let mut badge = Badge::find(db, badge.id.unwrap()).await.unwrap();
    badge.save(db).await.unwrap();
    assert!(badge.image.is_loaded());
    badge.image.remove();
    assert_eq!(badge.save(db).await.unwrap_err().to_string(), "Validation failed: Image can't be blank");
    assert_eq!(site.count("active_storage_attachments").await, 1);
    assert_eq!(site.count("active_storage_blobs").await, 1, "nothing was kept that didn't belong to a valid record");
}

#[tokio::test]
async fn failures_leave_nothing_behind() {
    let site = Site::new("failures").await;
    let (db, storage) = (site.db(), site.app.storage());
    let mut user = User { name: "Trouble".into(), avatar: photo("a.png").into(), documents: text("b.txt").into(), ..Default::default() };
    assert_eq!(user.save(db).await.unwrap_err().to_string(), "no");
    assert!(user.is_new_record() && user.avatar.has_changes() && user.avatar.required().unwrap().id.is_none());
    assert_eq!((site.files.keys().len(), site.count("active_storage_blobs").await), (0, 0));
    // The files can be uploaded once more.
    user.name = "Ada".into();
    user.save(db).await.unwrap();
    assert_eq!(site.files.keys().len(), 2);

    // Everything around it is undone later.
    let mut other = User { name: "Bob".into(), avatar: photo("bob.png").into(), ..Default::default() };
    let undone: noolara::Result<()> = db
        .transaction(async |tx| {
            other.save(&tx).await?;
            storage.upload(&tx, text("loose.txt")).await?;
            assert_eq!(site.files.keys().len(), 4);
            Err(Error::msg("undone"))
        })
        .await;
    assert!(undone.is_err());
    drop(other);
    for _ in 0..200 {
        if site.files.keys().len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!((site.files.keys().len(), site.count("active_storage_blobs").await), (2, 2));

    // Files are only deleted when the transaction ends well.
    let first = user.avatar.required().unwrap().clone();
    let undone: noolara::Result<()> = db
        .transaction(async |tx| {
            user.avatar.remove();
            user.save(&tx).await?;
            user.documents.clear();
            user.save(&tx).await?;
            Err(Error::msg("undone"))
        })
        .await;
    assert!(undone.is_err());
    assert_eq!(site.left([&first]).await, [true]);
    let user = User::query().includes("documents").includes("avatar").find(db, user.id.unwrap()).await.unwrap();
    assert_eq!((user.avatar.required().unwrap(), user.documents.get().unwrap().len()), (&first, 1));
    storage.download(&user.documents.get().unwrap()[0]).await.unwrap();
}

#[tokio::test]
async fn files_of_destroyed_records() {
    let site = Site::new("destroyed").await;
    let db = site.db();
    let user = User {
        name: "Ada".into(),
        avatar: photo("a.png").into(),
        documents: vec![text("b.txt"), text("c.txt")].into(),
        contract: text("contract.txt").into(),
        ..Default::default()
    };
    let user = User::create(db, user).await.unwrap();
    let (avatar, contract) = (user.avatar.required().unwrap(), user.contract.required().unwrap());
    assert_eq!((contract.service_name.as_str(), site.archive.keys().len()), ("archive", 1));
    let documents = user.documents.get().unwrap();

    // A second user has one of them, too.
    let bob = User { name: "Bob".into(), avatar: Attachable::from(avatar).into(), ..Default::default() };
    let bob = User::create(db, bob).await.unwrap();
    assert_eq!(bob.avatar.required().unwrap().blob().id, avatar.blob().id);

    // A copy of a record has no files.
    let copy = user.dup();
    assert!(copy.avatar.get().unwrap().is_none() && !copy.avatar.has_changes());

    User::find(db, user.id.unwrap()).await.unwrap().destroy(db).await.unwrap();
    assert_eq!(site.left([avatar, &documents[0], &documents[1], contract]).await, [true, false, false, true]);
    bob.destroy(db).await.unwrap();
    assert_eq!(site.left([avatar]).await, [false]);
    assert_eq!(site.count("active_storage_attachments").await, 0);

    // An attached file can't be deleted by accident.
    let user = User::create(db, User { name: "Eve".into(), avatar: photo("eve.png").into(), ..Default::default() }).await.unwrap();
    let avatar = user.avatar.required().unwrap();
    site.app.storage().purge(db, avatar).await.unwrap();
    assert_eq!(site.left([avatar]).await, [true]);
    avatar.purge(db).await.unwrap();
    assert_eq!(site.left([avatar]).await, [false]);
    assert!(user.avatar(db).await.unwrap().is_some(), "it is loaded");
    assert!(User::find(db, user.id.unwrap()).await.unwrap().avatar(db).await.unwrap().is_none());
}

#[tokio::test]
async fn files_without_records() {
    let site = Site::new("loose").await;
    let (db, storage) = (site.db(), site.app.storage());
    let blob = storage.upload(db, text("../../etc/one\u{202e}.txt").with_metadata("pages", 3)).await.unwrap();
    assert_eq!((blob.filename.as_str(), blob.metadata.get("pages")), ("one.txt", Some(&json!(3))));
    assert_eq!(storage.download(&blob).await.unwrap(), "This is ../../etc/one\u{202e}.txt");
    assert_eq!(storage.open(&blob, Some(5..7)).await.unwrap().into_bytes().await.unwrap(), "is");
    let signed_id = storage.signed_id(&blob).unwrap();
    assert_eq!(storage.find_signed(db, &signed_id).await.unwrap().unwrap(), blob);
    assert_eq!(storage.upload(db, Attachable::from_signed_id(&signed_id)).await.unwrap(), blob);
    assert!(storage.find_signed(db, &format!("{signed_id}x")).await.unwrap().is_none());

    let path = site.dir.path().join("numbers.csv");
    std::fs::write(&path, "a,b\n1,2\n").unwrap();
    let csv = storage.upload(db, Attachable::from_path(&path).await.unwrap()).await.unwrap();
    assert_eq!((csv.filename.as_str(), csv.content_type.as_str(), csv.byte_size), ("numbers.csv", "text/csv", 8));
    let custom = storage.upload(db, text("logo.txt").with_key("logos/main")).await.unwrap();
    assert_eq!(custom.key, "logos/main");
    assert!(storage.upload(db, text("other.txt").with_key("logos/main")).await.unwrap_err().to_string().contains("already"));
    assert_eq!(storage.download(&custom).await.unwrap(), "This is logo.txt");

    let mut user = ada(&site).await;
    user.documents.attach(csv.clone());
    user.save(db).await.unwrap();
    assert_eq!(storage.purge_unattached(db, Duration::hours(1)).await.unwrap(), 0);
    Query::<()>::table("active_storage_blobs").update_all(db, &[("created_at", (now() - Duration::days(3)).into())]).await.unwrap();
    let recent = storage.upload(db, text("recent.txt")).await.unwrap();
    assert_eq!(Blob::unattached().count(db).await.unwrap(), 3);
    site.app.jobs().perform_later(PurgeUnattachedJob::default()).await.unwrap();
    assert_eq!(site.left([&blob, &csv, &custom, &recent]).await, [false, true, false, true]);
    storage.purge(db, &blob).await.unwrap();
}

fn routes(r: &mut Router) {
    r.get("/users/:id/edit", |c: Context| async move {
        let user = User::query().includes("avatar").includes("documents").find(c.db()?, c.id()?).await?;
        c.render("edit", context! { user })
    });
    r.patch("/users/:id", |c: Context| async move {
        let mut user = User::query().includes("avatar").includes("documents").find(c.db()?, c.id()?).await?;
        let params = c.params().expect("user", &["name", "avatar", "documents[]", "contract"])?;
        match user.update(c.db()?, &params).await {
            Ok(()) => c.json(&User::query().includes("avatar").includes("documents").find(c.db()?, user.id.unwrap()).await?),
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "edit", context! { user, errors }),
            Err(e) => Err(e),
        }
    });
    r.get("/users/:id/contract", |c: Context| async move {
        let user = User::query().includes("contract").find(c.db()?, c.id()?).await?;
        c.send_blob(user.contract.required()?).await
    });
    r.get("/albums/:id", |c: Context| async move {
        let album = Album::query().includes("cover").includes("photos").find(c.db()?, c.id()?).await?;
        c.render("album", context! { album })
    });
    r.get("/albums/:id/cover", |c: Context| async move {
        let album = Album::query().includes("cover").find(c.db()?, c.id()?).await?;
        c.send_variant(&album.cover.required()?.variant("wide")?).await
    });
}

/// Has images in several versions.
#[derive(Model, Debug, Clone, Default, Serialize)]
struct Album {
    id: Id,
    #[has_one_attached(
        variant(name = "thumb", resize_to_fill = [20, 20], preprocessed),
        variant(name = "wide", resize_to_limit = [30, _], format = "jpeg", quality = 70)
    )]
    cover: HasOneAttached,
    #[has_many_attached(variant(name = "small", crop = [0, 0, 30, 40], rotate = 90, resize_to_limit = [10, 10], background = "#ff0000", grayscale))]
    photos: HasManyAttached,
}
impl Model for Album {}

impl Site {
    async fn change(&self, user: &User, fields: &[(&str, &str)], files: &[(&str, UploadedFile)]) -> serde_json::Value {
        let path = format!("/users/{}", user.id);
        self.client.multipart("PATCH", &path, fields, files).await.assert_ok().json()
    }
}

fn filenames(user: &serde_json::Value) -> Vec<&str> {
    user["documents"].as_array().unwrap().iter().map(|file| file["filename"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn forms_with_files() {
    let site = Site::new("forms").await;
    let user = ada(&site).await;
    let changed = site.change(&user, &[("user[name]", "Ada L.")], &[("user[avatar]", photo("ada.png"))]).await;
    assert_eq!((&changed["name"], &changed["avatar"]["filename"]), (&json!("Ada L."), &json!("ada.png")));
    let (avatar, signed_id) = (changed["avatar"]["url"].as_str().unwrap(), changed["avatar"]["signed_id"].as_str().unwrap());
    assert_eq!(avatar, format!("/storage/blobs/{signed_id}/ada.png"));
    site.client.get(avatar).await.assert_ok().assert_header("content-type", "image/png");

    // A form that isn't about the file, or in which none was chosen, leaves it alone.
    let changed = site.change(&user, &[("user[name]", "Ada")], &[("user[avatar]", UploadedFile::new("", "", ""))]).await;
    assert_eq!(changed["avatar"]["filename"], "ada.png");
    let changed = site.change(&user, &[("user[avatar]", signed_id)], &[]).await;
    assert_eq!(changed["avatar"]["signed_id"], signed_id);
    let changed = site.change(&user, &[("user[avatar]", "")], &[]).await;
    assert_eq!(changed["avatar"], json!(null));

    // Files are added, unless the form has a list of all.
    let new = |name: &str| ("user[documents][]", UploadedFile::new(name, "", "x"));
    let changed = site.change(&user, &[], &[new("1.txt"), new("2.txt")]).await;
    assert_eq!(filenames(&changed), ["1.txt", "2.txt"]);
    let changed = site.change(&user, &[], &[new("3.txt")]).await;
    assert_eq!(filenames(&changed), ["1.txt", "2.txt", "3.txt"]);
    let id = |n: usize| ("user[documents][]", changed["documents"][n]["signed_id"].as_str().unwrap());
    let listed = site.change(&user, &[id(2), id(0)], &[new("4.txt")]).await;
    assert_eq!(filenames(&listed), ["1.txt", "3.txt", "4.txt"]);
    let listed = site.change(&user, &[("user[documents][]", ""), id(0), id(0)], &[]).await;
    assert_eq!(filenames(&listed), ["1.txt"]);
    let listed = site.change(&user, &[("user[documents][]", "")], &[]).await;
    assert_eq!(filenames(&listed), [""; 0]);
    assert_eq!(site.count("active_storage_attachments").await, 0);

    // Whoever sends the same file twice wants it once.
    let (db, storage) = (site.db(), site.app.storage());
    let (one, two) = (storage.upload(db, text("5.txt")).await.unwrap(), storage.upload(db, text("6.txt")).await.unwrap());
    let sent = [&one, &two, &one, &two, &one].map(|blob| storage.signed_id(blob).unwrap());
    let changed = site.change(&user, &sent.each_ref().map(|id| ("user[documents][]", id.as_str())), &[]).await;
    assert_eq!(filenames(&changed), ["5.txt", "6.txt"]);
    let mut again = User::query().includes("documents").find(db, user.id.unwrap()).await.unwrap();
    again.documents.attach(two.clone());
    again.documents.attach(text("7.txt"));
    again.save(db).await.unwrap();
    let names = |user: &User| user.documents.get().unwrap().iter().map(|file| file.filename.clone()).collect::<Vec<_>>();
    assert_eq!(names(&again), ["5.txt", "6.txt", "7.txt"]);
    again.documents.set([two, one.clone(), one]);
    again.save(db).await.unwrap();
    assert_eq!((names(&again).len(), site.count("active_storage_attachments").await), (2, 2));

    // Nobody gets at files by guessing.
    let path = format!("/users/{}", user.id);
    std::fs::create_dir_all(site.dir.path().join("app/views")).unwrap();
    let form = "{{ errors.full_messages | join(', ') }}";
    std::fs::write(site.dir.path().join("app/views/edit.html"), form).unwrap();
    let refused = site.client.patch_form(&path, &[("user[avatar]", "17")]).await.assert_status(422);
    assert_eq!(refused.body, "Avatar is invalid");
    site.change(&user, &[], &[("user[avatar]", photo("me.png"))]).await;
    let nonsense = json!({ "user": { "avatar": { "id": 1 }, "name": "Ada" } });
    let changed: serde_json::Value = site.client.patch_json(&path, &nonsense).await.assert_ok().json();
    assert_eq!(changed["avatar"]["filename"], "me.png");
}

#[tokio::test]
async fn pages_with_files() {
    let site = Site::new("pages").await;
    let views = site.dir.path().join("app/views");
    std::fs::create_dir_all(&views).unwrap();
    let page = r#"{% if user.avatar %}{{ image_tag(user.avatar, alt="Me") }} {{ user.avatar.width }}x{{ user.avatar.height }}{% endif %}
{% for file in user.documents %}{{ link_to(file.filename, file) }} {{ file.byte_size | number_to_human_size }} {{ file.url(disposition="attachment") }}
{% endfor %}{% call(f) form_with(model=user, url="/") %}{{ f.file_field("avatar", accept="image/*", direct_upload=true) }}
{{ f.file_field("documents", multiple=true) }} {{ f.uploaded_files("documents") | map(attribute="filename") | join(" ") }}{% endcall %}
{{ url_for(user.documents[0]) }} {{ picture_tag(user.avatar, "a.png") }}"#;
    std::fs::write(views.join("edit.html"), page).unwrap();
    let mut user = User { name: "Ada".into(), avatar: photo("ada.png").into(), ..Default::default() };
    user.documents.attach(Attachable::new("Ça va?.txt", "hello"));
    let user = User::create(site.db(), user).await.unwrap();
    let html = site.client.get(&format!("/users/{}/edit", user.id)).await.assert_ok().body;
    let url = |blob: &Blob| site.app.storage().url(blob).unwrap();
    let (avatar, document) = (url(user.avatar.required().unwrap()), url(&user.documents.get().unwrap()[0]));
    assert!(document.ends_with("/%C3%87a%20va%3F.txt"), "{document}");
    for expected in [
        format!("<img src=\"{avatar}\" alt=\"Me\"> 20x10\n"),
        format!("<a href=\"{document}\">Ça va?.txt</a> 5 Bytes {document}?disposition=attachment\n"),
        "<input type=\"file\" name=\"user[avatar]\" id=\"user_avatar\" data-direct-upload-url=\"/storage/direct_uploads?token=".into(),
        "<input type=\"file\" name=\"user[documents][]\" id=\"user_documents\" multiple>".into(),
        "enctype=\"multipart/form-data\"".into(),
        format!("\n{document} <picture><source srcset=\"{avatar}\" type=\"image/png\"><img src=\"/assets/a.png\"></picture>"),
    ] {
        assert!(html.contains(&expected), "{expected}\n\n{html}");
    }

    // A form with errors keeps what was sent to the service before it, but not other files, and
    // the page still shows what is stored.
    let sent = site.app.storage().upload(site.db(), text("sent.txt")).await.unwrap();
    let signed_id = site.app.storage().signed_id(&sent).unwrap();
    let fields = [("user[name]", ""), ("user[documents][]", signed_id.as_str())];
    let files = [("user[documents][]", UploadedFile::new("lost.txt", "", "x")), ("user[avatar]", photo("other.png"))];
    let edit = site.client.multipart("PATCH", &format!("/users/{}", user.id), &fields, &files).await.assert_status(422).body;
    let hidden = format!("<input type=\"hidden\" name=\"user[documents][]\" value=\"{signed_id}\" autocomplete=\"off\">");
    assert!(edit.contains(&format!("{hidden}<input type=\"file\"")) && edit.contains("multiple> sent.txt</form>"), "{edit}");
    assert!(edit.contains(&avatar) && edit.contains(&document) && !edit.contains("lost.txt") && !edit.contains("other.png"), "{edit}");
}

/// Knows how long texts are.
struct Lines;

impl Analyzer for Lines {
    fn accepts(&self, blob: &Blob) -> bool {
        blob.is_text()
    }
    async fn analyze(&self, blob: &Blob, file: &Path) -> noolara::Result<Metadata> {
        let text = std::fs::read_to_string(file)?;
        assert_eq!(text.len() as i64, blob.byte_size);
        match text.as_str() {
            "broken" => Err(Error::Status(422, "it's broken".into())),
            "busy" => Err(Error::msg("not now")),
            _ => Ok(Metadata::from_iter([("lines", text.lines().count())])),
        }
    }
}

#[tokio::test]
async fn what_is_in_files() {
    let site = Site::with("analysis", |app| app.analyzer(Lines)).await;
    let (db, jobs) = (site.db(), site.app.jobs());
    let mut user = User { name: "Ada".into(), avatar: photo("ada.png").into(), ..Default::default() };
    user.documents.attach(Attachable::new("a.txt", "1\n2\n3").with_metadata("by", "Ada"));
    user.save(db).await.unwrap();
    let id = user.documents.get().unwrap()[0].blob().id.unwrap();
    // Nobody has something to say about photos.
    assert_eq!(jobs.enqueued_of::<AnalyzeJob>(), [AnalyzeJob { blob_id: id }]);
    let (_, events) = site.client.capture_events("analyze.storage", async { jobs.perform_enqueued().await.unwrap() }).await;
    assert_eq!((events.len(), &events[0].payload["key"]), (1, &json!(user.documents.get().unwrap()[0].key)));
    let blob = Blob::find(db, id).await.unwrap();
    assert_eq!(json!(blob.metadata), json!({ "by": "Ada", "lines": 3, "analyzed": true }));
    assert!(blob.is_analyzed() && !user.avatar.required().unwrap().is_analyzed());

    // Once is enough, whoever has it.
    let mut other = ada(&site).await;
    other.documents.extend([Attachable::from(blob), Attachable::new("b.txt", "broken")]);
    other.save(db).await.unwrap();
    let broken = other.documents.get().unwrap()[1].blob().clone();
    assert_eq!(jobs.enqueued_of::<AnalyzeJob>(), [AnalyzeJob { blob_id: broken.id.unwrap() }]);
    // It doesn't get better, so nobody tries it again.
    assert_eq!(jobs.perform_enqueued().await.unwrap(), 1);
    assert!(!Blob::find(db, broken.id.unwrap()).await.unwrap().is_analyzed());
    let mut busy = site.app.storage().upload(db, Attachable::new("c.txt", "busy")).await.unwrap();
    assert_eq!(jobs.perform_now(AnalyzeJob { blob_id: busy.id.unwrap() }).await.unwrap_err().to_string(), "not now");
    assert_eq!(busy.analyze(db).await.unwrap_err().to_string(), "not now");
    assert_eq!(jobs.perform_now(AnalyzeJob { blob_id: 0 }).await.ok(), Some(()), "it's gone in the meantime");

    // Without the job.
    let mut photo = site.app.storage().upload(db, photo("a.png")).await.unwrap();
    photo.analyze(db).await.unwrap();
    assert_eq!(json!(photo.metadata), json!({ "width": 20, "height": 10, "analyzed": true }));
}

#[tokio::test]
async fn files_for_other_programs() {
    let site = Site::with("local", |app| app.analyzer(Lines)).await;
    let (db, storage) = (site.db(), site.app.storage());
    // The files of this service are in memory, so there is a copy for as long as somebody needs it.
    let blob = storage.upload(db, text("a.txt")).await.unwrap();
    let copy = storage.local_file(&blob).await.unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), b"This is a.txt");
    let path: PathBuf = copy.to_path_buf();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    drop(copy);
    assert!(!path.exists());

    let local = storage.upload(db, text("b.txt").with_service("local")).await.unwrap();
    let file = storage.local_file(&local).await.unwrap();
    assert!(file.starts_with(site.dir.path()), "{}", file.display());
    assert_eq!(std::fs::read(&file).unwrap(), b"This is b.txt");
    let path = file.to_path_buf();
    drop(file);
    assert!(path.exists(), "it belongs to the service");

    std::fs::remove_file(path).unwrap();
    assert!(matches!(storage.local_file(&local).await, Err(Error::RecordNotFound(_))));
    site.files.delete(&blob.key).await.unwrap();
    assert!(matches!(storage.local_file(&blob).await, Err(Error::RecordNotFound(_))));
    // If only a part of it arrives, that says nothing about the file.
    let info = FileInfo { key: blob.key.clone(), byte_size: 4, ..Default::default() };
    site.files.upload(&info, "This".into()).await.unwrap();
    let problem = storage.local_file(&blob).await.unwrap_err();
    assert_eq!(
        (problem.status(), problem.to_string()),
        (500, "the service files sends something else: a.txt hasn't arrived completely".into())
    );
}

#[tokio::test]
async fn how_files_are_sent() {
    let site = Site::new("sent").await;
    let (db, storage, client) = (site.db(), site.app.storage(), &site.client);
    let blob = storage.upload(db, text("notes.txt")).await.unwrap();
    let url = storage.url(&blob).unwrap();
    let whole = client.get(&url).await.assert_ok();
    assert_eq!(whole.body, "This is notes.txt");
    for (name, value) in [
        ("content-type", "text/plain"),
        ("content-disposition", "inline; filename=\"notes.txt\""),
        ("cache-control", "private, max-age=31536000, immutable"),
        ("accept-ranges", "bytes"),
        ("content-length", "17"),
    ] {
        let found =
            if name == "content-length" { whole.response.body.size().map(|n| n.to_string()) } else { whole.header(name).map(String::from) };
        assert_eq!(found.as_deref(), Some(value), "{name}");
    }
    let etag = whole.header("etag").unwrap();
    client.request(Request::new("GET", &url).with_header("if-none-match", etag)).await.assert_status(304);
    let part = client.request(Request::new("GET", &url).with_header("range", "bytes=5-6")).await.assert_status(206);
    assert_eq!((part.body.as_str(), part.header("content-range")), ("is", Some("bytes 5-6/17")));
    client.request(Request::new("GET", &url).with_header("range", "bytes=50-")).await.assert_status(416);
    let head = client.head(&url).await.assert_ok();
    assert_eq!((head.body.as_str(), head.header("content-length")), ("", Some("17")));
    let saved = client.get(&storage.download_url(&blob).unwrap()).await.assert_ok();
    assert_eq!(saved.header("content-disposition"), Some("attachment; filename=\"notes.txt\""));
    client.get("/storage/blobs/forged/notes.txt").await.assert_status(404);
    client.get(&url.replace("/blobs/", "/other/")).await.assert_status(404);
    assert_eq!(client.request(Request::new("DELETE", &url)).await.status, 404);

    // Nothing that could run in the name of this site.
    for (name, content) in
        [("a.html", "<html></html>"), ("a.svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"), ("a.js", "alert(1)")]
    {
        let blob = storage.upload(db, Attachable::new(name, content)).await.unwrap();
        let sent = client.get(&storage.url(&blob).unwrap()).await.assert_ok();
        assert_eq!(sent.header("content-type"), Some("application/octet-stream"), "{name}");
        assert!(sent.header("content-disposition").unwrap().starts_with("attachment"), "{name}");
        assert_eq!(sent.header("x-content-type-options"), Some("nosniff"));
    }

    // For a while.
    let url = storage.temporary_url(&blob, Duration::minutes(1)).unwrap();
    client.get(&url).await.assert_ok().assert_header("cache-control", "private, max-age=300");
    client.get(&storage.temporary_url(&blob, Duration::seconds(-1)).unwrap()).await.assert_status(404);

    // An action of the app decides who gets it.
    let user = User { name: "Ada".into(), contract: text("contract.txt").into(), ..Default::default() };
    let user = User::create(db, user).await.unwrap();
    let contract = client.get(&format!("/users/{}/contract", user.id)).await.assert_ok();
    assert_eq!(
        (contract.body.as_str(), contract.header("cache-control")),
        ("This is contract.txt", Some("max-age=0, private, must-revalidate"))
    );

    // The database knows of a file that the service doesn't have.
    site.files.delete(&blob.key).await.unwrap();
    client.get(&storage.url(&blob).unwrap()).await.assert_status(404);
}

/// A service that browsers can reach themselves.
struct Cloud(Memory);

impl Service for Cloud {
    async fn upload(&self, file: &FileInfo, content: Body) -> noolara::Result<()> {
        self.0.upload(file, content).await
    }
    async fn download(&self, key: &str, range: Option<Range<u64>>) -> noolara::Result<Body> {
        self.0.download(key, range).await
    }
    async fn delete(&self, key: &str) -> noolara::Result<()> {
        self.0.delete(key).await
    }
    async fn exists(&self, key: &str) -> noolara::Result<bool> {
        self.0.exists(key).await
    }
    fn url(&self, file: &FileInfo, access: &Access<'_>) -> noolara::Result<Option<String>> {
        let Access { content_type, content_disposition, expires_in } = access;
        Ok(Some(format!("https://cloud.test/{}?{content_type};{content_disposition};{}", file.key, expires_in.num_seconds())))
    }
    fn destination(&self, file: &FileInfo, _: Duration) -> noolara::Result<Option<Destination>> {
        let headers = BTreeMap::from([("Content-MD5".to_string(), file.checksum.clone())]);
        Ok(Some(Destination { url: format!("https://cloud.test/{}", file.key), headers }))
    }
}

#[tokio::test]
async fn services_with_urls() {
    let cloud = Arc::new(Cloud(Memory::default()));
    let (own, proxied) = (cloud.clone(), Serve::Proxy);
    let site =
        Site::with("urls", |app| app.storage_service("cloud", own).configure(|config| config.storage.service = "cloud".into())).await;
    let (db, storage) = (site.db(), site.app.storage());
    let blob = storage.upload(db, text("a.txt")).await.unwrap();
    let sent = site.client.get(&storage.url(&blob).unwrap()).await.assert_status(302);
    let expected = format!("https://cloud.test/{}?text/plain;inline;%20filename=%22a.txt%22;300", blob.key);
    assert_eq!((sent.header("location"), sent.header("cache-control")), (Some(expected.as_str()), Some("private, max-age=150")));
    let url = storage.temporary_url(&blob, Duration::seconds(10)).unwrap();
    assert!(url.starts_with("https://cloud.test/") && url.ends_with(";10"), "{url}");

    // The app passes the files on, and a CDN may keep them.
    let site = Site::with("proxy", |app| {
        app.storage_service("cloud", cloud).configure(|config| {
            (config.storage.service, config.storage.serve) = ("cloud".into(), proxied);
            config.storage.host = "https://cdn.example.com/".into();
        })
    });
    let site = site.await;
    let blob = site.app.storage().upload(site.db(), text("b.txt")).await.unwrap();
    let url = site.app.storage().url(&blob).unwrap();
    let path = url.strip_prefix("https://cdn.example.com").unwrap();
    let sent = site.client.get(path).await.assert_ok();
    assert_eq!((sent.body.as_str(), sent.header("cache-control")), ("This is b.txt", Some("public, max-age=31536000, immutable")));
}

#[tokio::test]
async fn copies_in_other_places() {
    let dir = tempfile::tempdir().unwrap();
    let mirror = ServiceConfig::Mirror { primary: "files".into(), mirrors: vec!["disk".into(), "archive".into()] };
    let disk = ServiceConfig::Disk { root: dir.path().display().to_string() };
    let site = Site::with("mirror", |app| {
        app.configure(|config| {
            config.storage.services.extend([("both".to_string(), mirror), ("disk".to_string(), disk)]);
            config.storage.service = "both".into();
        })
    });
    let site = site.await;
    let (db, storage) = (site.db(), site.app.storage());
    let blob = storage.upload(db, text("a.txt")).await.unwrap();
    assert_eq!((blob.service_name.as_str(), site.files.keys().len(), site.archive.keys().len()), ("both", 1, 0));
    assert_eq!(site.app.jobs().perform_enqueued().await.unwrap(), 1);
    assert_eq!(site.archive.keys().len(), 1);
    let copy = noolara::storage::Disk::new(dir.path());
    assert!(copy.exists(&blob.key).await.unwrap());
    assert_eq!(storage.download(&blob).await.unwrap(), "This is a.txt");
    storage.purge(db, &blob).await.unwrap();
    assert_eq!((site.files.keys().len(), site.archive.keys().len(), copy.exists(&blob.key).await.unwrap()), (0, 0, false));
}

#[tokio::test]
async fn files_that_come_before_the_form() {
    let site = Site::new("direct").await;
    let (db, client) = (site.db(), &site.client);
    let url = site.app.storage().direct_uploads_url(None).unwrap();
    let content = png(3, 4);
    let checksum = BASE64.encode(Md5::digest(&content));
    let about =
        |size: usize| json!({ "blob": { "filename": "me.png", "content_type": "text/plain", "byte_size": size, "checksum": checksum } });

    client.post_json("/storage/direct_uploads", &about(33)).await.assert_status(403);
    client.post_json(&url, &json!({ "blob": { "filename": "me.png" } })).await.assert_status(400);
    client.post_json(&url, &about(2 << 30)).await.assert_status(413);
    let upload: serde_json::Value = client.post_json(&url, &about(33)).await.assert_ok().json();
    let signed_id = upload["signed_id"].as_str().unwrap();
    let place = upload["direct_upload"]["url"].as_str().unwrap();
    assert_eq!(upload["direct_upload"]["headers"], json!({ "Content-Type": "text/plain" }));

    // Nothing has arrived yet.
    let user = ada(&site).await;
    let mut unready = User::find(db, user.id.unwrap()).await.unwrap();
    unready.avatar.attach(Attachable::from_signed_id(signed_id));
    assert_eq!(unready.save(db).await.unwrap_err().to_string(), "Validation failed: Avatar is invalid");
    // Only what was announced is taken.
    let put = |path: &str, body: Vec<u8>| client.request(Request::new("PUT", path).with_body(body));
    assert_eq!(put(place, content[1..].to_vec()).await.status, 422);
    assert_eq!(put("/storage/uploads/forged", content.clone()).await.status, 404);
    put(place, content.clone()).await.assert_status(204);

    // What it is becomes clear when it's attached.
    let changed = site.change(&user, &[("user[avatar]", signed_id)], &[]).await;
    assert_eq!(
        (&changed["avatar"]["content_type"], &changed["avatar"]["metadata"]),
        (&json!("image/png"), &json!({ "width": 3, "height": 4 }))
    );
    assert_eq!(put(place, content.clone()).await.status, 404, "it can't be changed anymore");
    assert_eq!(site.count("active_storage_blobs").await, 1);
}

#[tokio::test]
async fn tables_of_earlier_versions() {
    let db = support::database("storage_upgrade").await;
    let all = noolara::storage::migrations();
    let migrate = async |list: Vec<&'static dyn Migration>| noolara::record::Migrator::from_refs(&db, list).migrate().await.unwrap();
    migrate(all[..1].to_vec()).await;
    let checksum = "5d41402abc4b2a76b9719d911017c592";
    let blob = [
        ("key", "abc".into()),
        ("filename", "old.txt".into()),
        ("content_type", "text/plain".into()),
        ("byte_size", 5.into()),
        ("checksum", checksum.into()),
        ("created_at", now().into()),
    ];
    Query::<()>::table("active_storage_blobs").insert(&db, &blob).await.unwrap();
    let blob_id: i64 = db.scalar("SELECT id FROM active_storage_blobs", &[]).await.unwrap();
    let link = [
        ("name", "avatar".into()),
        ("record_type", "User".into()),
        ("record_id", 7.into()),
        ("blob_id", blob_id.into()),
        ("created_at", now().into()),
    ];
    Query::<()>::table("active_storage_attachments").insert(&db, &link).await.unwrap();
    migrate(all.to_vec()).await;

    let dir = tempfile::tempdir().unwrap();
    let app =
        Application::with_config(config(&dir)).storage_service("files", Memory::default()).database(db.clone()).build().await.unwrap();
    let user = User { id: 7.into(), avatar: AttachedField::unloaded(), ..Default::default() };
    let avatar = user.avatar(&db).await.unwrap().unwrap();
    assert_eq!((avatar.filename.as_str(), avatar.service_name.as_str(), avatar.metadata.is_empty()), ("old.txt", "local", true));
    assert_eq!(app.storage().url(&avatar).unwrap().rsplit('/').next(), Some("old.txt"));
    noolara::record::Migrator::from_refs(&db, all.to_vec()).rollback(1).await.unwrap();
    migrate(all.to_vec()).await;
    assert_eq!(user.avatar(&db).await.unwrap().unwrap().filename, "old.txt");
}

/// Images in other sizes and formats.
#[cfg(feature = "images")]
mod variants {
    use super::*;
    use noolara::storage::{ImageFormat, Previewer, TransformJob, Variation};
    use std::io::Cursor;
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering::Relaxed;

    /// 60 x 40 pixels: the left half is green, the right one white.
    fn drawing() -> Vec<u8> {
        let image = image::RgbImage::from_fn(60, 40, |x, _| image::Rgb(if x < 30 { [0, 200, 0] } else { [255; 3] }));
        let mut content = Cursor::new(Vec::new());
        image.write_to(&mut content, image::ImageFormat::Png).unwrap();
        content.into_inner()
    }

    async fn album(site: &Site, cover: Attachable) -> Album {
        Album::create(site.db(), Album { cover: cover.into(), ..Default::default() }).await.unwrap()
    }

    fn size_of(content: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory(content).unwrap();
        (image.width(), image.height())
    }

    impl Site {
        /// The page of an album, made of this template.
        async fn page(&self, album: &Album, template: &str) -> noolara::testing::TestResponse {
            let views = self.dir.path().join("app/views");
            std::fs::create_dir_all(&views).unwrap();
            std::fs::write(views.join("album.html"), template).unwrap();
            self.client.get(&format!("/albums/{}", album.id)).await
        }
    }

    #[tokio::test]
    async fn versions_of_images() {
        let site = Site::new("variants").await;
        let (db, client) = (site.db(), &site.client);
        let album = album(&site, Attachable::new("a b.png", drawing())).await;
        let cover = album.cover.required().unwrap();

        // The one that a model wants early is there before anybody asks for it.
        let thumb = cover.variant("thumb").unwrap();
        let job = TransformJob { blob_id: cover.blob().id.unwrap(), variation: Variation::new().resize_to_fill(20, 20) };
        assert_eq!(site.app.jobs().enqueued_of::<TransformJob>(), [job]);
        assert_eq!((site.files.keys().len(), site.count("active_storage_variant_records").await), (1, 0));
        let (_, events) = client.capture_events("transform.storage", async { site.app.jobs().perform_enqueued().await.unwrap() }).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload, json!({ "key": cover.blob().key, "variation": Variation::new().resize_to_fill(20, 20) }));
        assert_eq!((site.files.keys().len(), site.count("active_storage_variant_records").await), (2, 1));
        assert_eq!(size_of(&thumb.download(db).await.unwrap()), (20, 20));
        assert_eq!(site.files.keys().len(), 2);

        // Others are made when a browser asks for them.
        let page = r#"{{ image_tag(album.cover.variant("thumb"), alt="") }}
{% set wide = album.cover.variant("wide") %}{{ wide.filename }} {{ wide.content_type }} {{ wide.width }}x{{ wide.height }} {{ wide.url }}
{{ album.cover.variant("wide", format="webp").url(disposition="attachment") }}
{{ album.cover.variant(resize_to_limit=[none, 10]) }}
{{ picture_tag(album.cover.variant("wide"), "a.png") }} {{ album.cover.is_variable }}"#;
        let html = site.page(&album, page).await.assert_ok().body;
        let lines: Vec<&str> = html.lines().collect();
        let url = site.app.storage().variant_url(&thumb).unwrap();
        assert!(url.starts_with("/storage/representations/") && url.ends_with("/a%20b.png"), "{url}");
        assert_eq!(lines[0], format!("<img src=\"{url}\" alt=\"\">"));
        let wide = lines[1].strip_prefix("a b.jpg image/jpeg 30x20 ").unwrap();
        let sent = client.get(wide).await.assert_ok();
        assert_eq!(size_of(&sent.response.body.clone().into_bytes().await.unwrap()), (30, 20));
        for (name, value) in [
            ("content-type", "image/jpeg"),
            ("content-disposition", "inline; filename=\"a b.jpg\""),
            ("cache-control", "private, max-age=31536000, immutable"),
        ] {
            assert_eq!(sent.header(name), Some(value), "{name}");
        }
        assert_eq!(site.files.keys().len(), 3);
        let again = Request::new("GET", wide).with_header("if-none-match", sent.header("etag").unwrap());
        client.request(again).await.assert_status(304);
        let webp = client.get(lines[2]).await.assert_ok();
        assert_eq!(
            (webp.header("content-type"), webp.header("content-disposition")),
            (Some("image/webp"), Some("attachment; filename=\"a b.webp\""))
        );
        let small = client.get(lines[3]).await.assert_ok();
        assert_eq!(size_of(&small.response.body.clone().into_bytes().await.unwrap()), (15, 10));
        assert_eq!(lines[4], format!("<picture><source srcset=\"{wide}\" type=\"image/jpeg\"><img src=\"/assets/a.png\"></picture> true"));
        assert_eq!(site.files.keys().len(), 5);

        // Not everybody may see it here.
        let own = client.get(&format!("/albums/{}/cover", album.id)).await.assert_ok();
        assert_eq!(
            (own.header("content-type"), own.header("cache-control")),
            (Some("image/jpeg"), Some("max-age=0, private, must-revalidate"))
        );

        // They go when the image does.
        let mut album = Album::query().find(db, album.id.unwrap()).await.unwrap();
        album.cover.remove();
        album.save(db).await.unwrap();
        site.app.jobs().perform_enqueued().await.unwrap();
        assert_eq!((site.files.keys().len(), site.count("active_storage_variant_records").await), (0, 0));
        client.get(wide).await.assert_status(404);
    }

    #[tokio::test]
    async fn addresses_of_variants() {
        let site = Site::new("variant_urls").await;
        let (storage, client) = (site.app.storage(), &site.client);
        let album = album(&site, Attachable::new("a.png", drawing())).await;
        let blob = album.cover.required().unwrap().blob();
        let url = storage.variant_url(&blob.variant(Variation::new().format(ImageFormat::Webp)).unwrap()).unwrap();
        client.get(&url).await.assert_ok();
        // Nobody can make up other sizes, or use the address for something else.
        let (_, token) = url.split_once("/representations/").unwrap();
        let (data, rest) = token.split_once("--").unwrap();
        client.get(&format!("/storage/representations/{data}x--{rest}")).await.assert_status(404);
        client.get(&format!("/storage/blobs/{token}")).await.assert_status(404);
        let id = storage.signed_id(blob).unwrap();
        client.get(&format!("/storage/representations/{id}/a.png")).await.assert_status(404);

        let page = "{% for seconds in [60, -1] %}{{ album.cover.variant('thumb').url(expires_in=seconds) }}\n{% endfor %}";
        let html = site.page(&album, page).await.assert_ok().body;
        let urls: Vec<&str> = html.lines().collect();
        client.get(urls[0]).await.assert_ok().assert_header("cache-control", "private, max-age=300");
        client.get(urls[1]).await.assert_status(404);

        for (template, problem) in [
            ("album.cover.variant('huge')", "there is no variant \"huge\" of this file, the model has thumb, wide"),
            ("album.cover.variant(resize_to_limit=[10])", "`resize_to_limit` of a variant is [width, height]"),
            ("album.cover.variant(crop=10)", "`crop` of a variant is [x, y, width, height]"),
            ("album.cover.variant(rotate=45)", "`rotate` of a variant is 90, 180 or 270"),
            ("album.cover.variant(background='red')", "`background` of a variant is a colour like \"#ffcc00\""),
            ("album.cover.variant(format='gif')", "`format` of a variant is \"jpeg\", \"png\" or \"webp\""),
            ("album.cover.variant(blur=3)", "unknown keyword argument 'blur'"),
        ] {
            let shown = site.page(&album, &format!("{{{{ {template} }}}}")).await.assert_status(500).body;
            assert!(noolara::support::strip_tags(&shown).contains(problem), "{problem}\n{shown}");
        }
    }

    /// Visitors choose the files, so pages have to work with all of them.
    #[tokio::test]
    async fn files_without_variants() {
        let site = Site::new("invariable").await;
        let (storage, client) = (site.app.storage(), &site.client);
        let page = "{{ image_tag(album.cover.variant('thumb')) }} {{ album.cover.is_variable }}";
        for (name, content) in [("a.svg", "<svg></svg>"), ("a.pdf", "%PDF-1.4"), ("a.txt", "text")] {
            let album = album(&site, Attachable::new(name, content)).await;
            let blob = album.cover.required().unwrap().blob();
            assert!(site.app.jobs().enqueued_of::<TransformJob>().is_empty());
            assert!(blob.variant(Variation::new()).unwrap_err().to_string().starts_with("there are no variants of a."), "{name}");
            let expected = format!("<img src=\"{}\"> false", storage.url(blob).unwrap());
            assert_eq!(site.page(&album, page).await.assert_ok().body, expected);
        }

        // It only looks like an image.
        let broken = album(&site, Attachable::new("a.png", png(20, 10))).await;
        assert_eq!(site.app.jobs().enqueued_of::<TransformJob>().len(), 1);
        let variant = broken.cover.required().unwrap().variant("thumb").unwrap();
        assert!(variant.process(site.db()).await.unwrap_err().to_string().starts_with("the image can't be used: "));
        client.get(&storage.variant_url(&variant).unwrap()).await.assert_status(422);
        assert_eq!((site.files.keys().len(), site.count("active_storage_variant_records").await), (4, 0));

        // It would need too much memory.
        let site = Site::with("megapixels", |app| app.configure(|config| config.storage.max_megapixels = 0)).await;
        let album = album(&site, Attachable::new("a.png", drawing())).await;
        let problem = album.cover.required().unwrap().variant("wide").unwrap().process(site.db()).await.unwrap_err();
        assert_eq!(problem.to_string(), "the image can't be used: 60 x 40 pixels are too many");
    }

    /// Knows what is on plans, and counts how often it's asked.
    #[derive(Clone, Default)]
    struct Plans(Arc<AtomicUsize>);

    impl Previewer for Plans {
        fn accepts(&self, blob: &Blob) -> bool {
            blob.filename.ends_with(".plan")
        }
        async fn preview(&self, blob: &Blob, file: &Path) -> noolara::Result<Vec<u8>> {
            self.0.fetch_add(1, Relaxed);
            let content = std::fs::read(file)?;
            assert_eq!(content.len() as i64, blob.byte_size);
            match content.as_slice() {
                b"broken" => Err(Error::Status(422, "this plan makes no sense".into())),
                b"busy" => Err(Error::msg("not now")),
                b"empty" => Ok(b"This is no image".to_vec()),
                _ => Ok(drawing()),
            }
        }
    }

    #[tokio::test]
    async fn images_of_other_files() {
        let asked = Plans::default();
        let site = Site::with("previews", |app| app.previewer(asked.clone())).await;
        let (db, client) = (site.db(), &site.client);
        let count = async || (asked.0.load(Relaxed), site.files.keys().len(), site.count("active_storage_variant_records").await);
        let first = album(&site, Attachable::new("a b.plan", "house")).await;
        let cover = first.cover.required().unwrap();
        assert_eq!((cover.is_variable(), cover.is_previewable(), cover.is_representable()), (false, true, true));
        let problem = cover.variant("thumb").unwrap_err().to_string();
        assert_eq!(problem, "there are no variants of a b.plan, because it's application/octet-stream. It can have a `preview`");

        // The variants are made of the image that stands for the file, which is made only once.
        let thumb = cover.representation("thumb").unwrap();
        assert_eq!((thumb.width(), thumb.filename().as_str(), thumb.content_type()), (None, "a b.png", "image/png"));
        assert_eq!(site.app.jobs().enqueued_of::<TransformJob>().len(), 1);
        let (_, events) = client.capture_events("storage", async { site.app.jobs().perform_enqueued().await.unwrap() }).await;
        let names: Vec<&str> = events.iter().map(|event| event.name.as_str()).collect();
        let expected = ["download", "preview", "upload", "download", "transform", "upload"].map(|what| format!("{what}.storage"));
        assert_eq!(names, expected);
        assert_eq!(events[1].payload, json!({ "key": cover.blob().key }));
        assert_eq!(count().await, (1, 3, 2));
        assert_eq!(size_of(&thumb.download(db).await.unwrap()), (20, 20));

        let page = r#"{{ image_tag(album.cover.representation("wide")) }}
{% set wide = album.cover.preview("wide") %}{{ wide.filename }} {{ wide.content_type }} {{ wide.width }}x{{ wide.height }} {{ wide.url }}
{{ album.cover.preview(resize_to_limit=[none, 10], format="webp") }}
{{ image_tag(album.cover.variant("wide")) }} {{ album.cover.is_previewable }} {{ album.cover.is_representable }}"#;
        let html = site.page(&first, page).await.assert_ok().body;
        let lines: Vec<&str> = html.lines().collect();
        let wide = lines[1].strip_prefix("a b.jpg image/jpeg 30x20 ").unwrap();
        assert_eq!(lines[0], format!("<img src=\"{wide}\">"));
        let sent = client.get(wide).await.assert_ok().assert_header("content-type", "image/jpeg");
        assert_eq!(size_of(&sent.response.body.into_bytes().await.unwrap()), (30, 20));
        let sent = client.get(lines[2]).await.assert_ok().assert_header("content-type", "image/webp");
        assert_eq!(size_of(&sent.response.body.into_bytes().await.unwrap()), (15, 10));
        // There are only variants of images, so this is the file itself.
        assert_eq!(lines[3], format!("<img src=\"{}\"> true true", site.app.storage().url(cover).unwrap()));
        assert_eq!(count().await, (1, 5, 4));

        // They go when the file does.
        cover.blob().purge(db).await.unwrap();
        assert_eq!(count().await, (1, 5, 4));
        first.destroy(db).await.unwrap();
        while site.app.jobs().perform_enqueued().await.unwrap() > 0 {}
        assert_eq!(count().await, (1, 0, 0));
        client.get(wide).await.assert_status(404);
    }

    #[tokio::test]
    async fn files_that_cannot_be_shown() {
        let asked = Plans::default();
        let site = Site::with("no_previews", |app| app.previewer(asked.clone())).await;
        let (db, storage) = (site.db(), site.app.storage());
        let page = "{{ image_tag(album.cover.representation('wide')) }} \
                    {{ video_tag('a.mp4', poster=album.cover.preview('wide')) }} {{ album.cover.is_representable }}";
        for (content, problem) in [("broken", "this plan makes no sense"), ("empty", "the file can't be used: its preview isn't an image")]
        {
            asked.0.store(0, Relaxed);
            let album = album(&site, Attachable::new("a.plan", content)).await;
            let blob = album.cover.required().unwrap().blob().clone();
            let url = storage.variant_url(&blob.preview(Variation::new().resize_to_limit(30, u32::MAX)).unwrap()).unwrap();
            assert!(site.page(&album, page).await.assert_ok().body.ends_with(" true"));
            assert_eq!(blob.representation(Variation::new()).unwrap().process(db).await.unwrap_err().to_string(), problem);
            // Nobody tries that again, and pages know it.
            assert!(!Blob::find(db, blob.id.unwrap()).await.unwrap().is_previewable());
            site.client.get(&url).await.assert_status(422);
            assert_eq!(asked.0.load(Relaxed), 1);
            let expected = format!("<img src=\"{}\"> <video src=\"/assets/a.mp4\"></video> false", storage.url(&blob).unwrap());
            assert_eq!(site.page(&album, page).await.assert_ok().body, expected);
        }

        // It may work later.
        let album = album(&site, Attachable::new("a.plan", "busy")).await;
        let blob = album.cover.required().unwrap().blob();
        assert_eq!(blob.preview(Variation::new()).unwrap().process(db).await.unwrap_err().to_string(), "not now");
        assert!(Blob::find(db, blob.id.unwrap()).await.unwrap().is_previewable());
        assert_eq!(site.count("active_storage_variant_records").await, 0);

        let text = storage.upload(db, text("a.txt")).await.unwrap();
        let problem = text.representation(Variation::new()).unwrap_err().to_string();
        assert_eq!(problem, "there is no preview of a.txt, because it's text/plain");
        // Nobody can draw a PDF here, because nothing is installed.
        let pdf = storage.upload(db, Attachable::new("a.pdf", "%PDF-1.4")).await.unwrap();
        assert!(!pdf.is_previewable());
    }

    #[tokio::test]
    async fn many_visitors_at_once() {
        let site = Site::new("variants_at_once").await;
        let mut album = Album::default();
        album.photos.extend([Attachable::new("a.png", drawing()), Attachable::new("b.png", drawing())]);
        let album = Album::create(site.db(), album).await.unwrap();
        let photos = album.photos.get().unwrap();
        let small: Vec<_> = photos.iter().map(|photo| photo.variant("small").unwrap()).collect();
        assert_eq!((small[0].width(), small[0].height()), (Some(10), Some(8)));
        let urls: Vec<String> = small.iter().cycle().take(12).map(|small| site.app.storage().variant_url(small).unwrap()).collect();
        let sent = futures_util::future::join_all(urls.iter().map(|url| site.client.get(url))).await;
        for response in sent {
            assert_eq!(size_of(&response.assert_ok().response.body.clone().into_bytes().await.unwrap()), (10, 8));
        }
        assert_eq!((site.files.keys().len(), site.count("active_storage_variant_records").await), (4, 2));

        // Another process has the same idea at the same time.
        let other = Application::with_config(site.app.config().clone()).database(site.db().clone());
        let other = other.storage_service("files", site.files.clone()).build().await.unwrap();
        let wide = photos[0].blob().variant(Variation::new().resize_to_limit(7, 7)).unwrap();
        let (one, two) =
            tokio::join!(site.app.storage().download_variant(site.db(), &wide), other.storage().download_variant(site.db(), &wide));
        assert_eq!(one.unwrap(), two.unwrap());
        assert_eq!((site.files.keys().len(), site.count("active_storage_variant_records").await), (5, 3));

        // If the transaction fails, there is nothing.
        let wide = photos[0].blob().variant(Variation::new().resize_to_limit(8, 8)).unwrap();
        let outcome: noolara::Result<()> = site
            .db()
            .transaction(async |tx| {
                wide.process(&tx).await?;
                Err(Error::msg("no"))
            })
            .await;
        assert_eq!(outcome.unwrap_err().to_string(), "no");
        for _ in 0..100 {
            if site.files.keys().len() == 5 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!((site.files.keys().len(), site.count("active_storage_variant_records").await), (5, 3));
    }
}

/// What is missing is said where it's used.
#[cfg(not(feature = "images"))]
#[tokio::test]
async fn variants_need_a_feature() {
    let site = Site::new("no_variants").await;
    let album = Album { cover: photo("a.png").into(), ..Default::default() };
    let album = Album::create(site.db(), album).await.unwrap();
    assert!(site.app.jobs().enqueued().is_empty());
    let thumb = album.cover.required().unwrap().variant("thumb").unwrap();
    for problem in [thumb.process(site.db()).await.unwrap_err(), site.app.storage().variant_url(&thumb).unwrap_err()] {
        assert!(problem.to_string().contains("the feature `images`"), "{problem}");
    }
}
