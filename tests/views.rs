//! What templates can do: links, tags, forms, partials, caching, languages and Turbo.

use minijinja::Value as Data;
use noolara::prelude::*;
use noolara::testing::TestClient;
use serde_json::json;
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Author {
    id: Id,
    #[validates(presence)]
    name: String,
}
impl Model for Author {
    fn to_param(&self) -> String {
        format!("{}-{}", self.id, noolara::support::parameterize(&self.name))
    }
}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Post {
    id: Id,
    #[validates(presence)]
    title: String,
    body: Option<String>,
    status: Option<String>,
    published: bool,
    price: Option<Decimal>,
    starts_at: Option<DateTime<Utc>>,
    released_on: Option<NaiveDate>,
    author_id: Option<i64>,
    author: BelongsTo<Author>,
    #[has_many(dependent = "destroy", nested(allow_destroy))]
    comments: HasMany<Comment>,
    #[has_and_belongs_to_many]
    tags: HasMany<Tag>,
    updated_at: Option<DateTime<Utc>>,
}
impl Model for Post {}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Comment {
    id: Id,
    #[validates(presence)]
    body: String,
    post_id: i64,
}
impl Model for Comment {}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Tag {
    id: Id,
    name: String,
}
impl Model for Tag {}

fn post() -> Post {
    let mut post = Post { id: 7.into(), title: "Tea & <Cake>".into(), ..Default::default() };
    post.starts_at = "2026-12-22T10:15:00Z".parse().ok();
    post.released_on = "2026-03-01".parse().ok();
    post.updated_at = post.starts_at;
    post
}

struct Site {
    client: TestClient,
    _dir: TempDir,
}

impl std::ops::Deref for Site {
    type Target = TestClient;
    fn deref(&self) -> &TestClient {
        &self.client
    }
}

impl Site {
    /// An app with these files in `app/views`, or elsewhere if they begin with `/`. Its pages all
    /// show `page.html`.
    async fn new(files: &[(&str, &str)], page: Data, change: impl FnOnce(Application) -> Application) -> Site {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(Environment::Test);
        config.root = dir.path().to_path_buf();
        config.database.url = String::new();
        config.views.reload = false;
        config.security.expose_detailed_errors = true;
        let site = |r: &mut Router| {
            let show = move |c: Context| {
                let page = page.clone();
                async move { c.render("page", &page) }
            };
            for (path, name) in [
                ("/posts", "posts"),
                ("/posts/new", "new_post"),
                ("/posts/:id", "post"),
                ("/posts/:id/edit", "edit_post"),
                ("/posts/:post_id/comments", "post_comments"),
                ("/posts/:post_id/comments/:id", "post_comment"),
                ("/admin/posts", "admin_posts"),
                ("/admin/posts/:id", "admin_post"),
                ("/authors", "authors"),
                ("/authors/:id", "author"),
            ] {
                r.get(path, show.clone()).name(name);
            }
        };
        for (file, content) in files {
            let path = file.strip_prefix('/').map_or_else(|| dir.path().join("app/views").join(file), |file| dir.path().join(file));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let app = change(Application::with_config(config).routes(site)).build().await.unwrap();
        Site { client: TestClient::new(app), _dir: dir }
    }
}

/// What `GET /posts/7?page=2` shows with this template.
async fn render(template: &str, page: Data) -> String {
    let site = Site::new(&[("page.html", template)], page, |app| app).await;
    let request = Request::new("GET", "/posts/7?page=2").with_header("referer", "http://localhost/posts?page=1");
    site.request(request).await.body
}

/// Check what each piece of a template turns into.
async fn check(page: Data, cases: &[(&str, &str)]) {
    let template = cases.iter().map(|(source, _)| *source).collect::<Vec<_>>().join("\n====\n");
    let html = render(&template, page).await;
    let parts: Vec<&str> = html.split("\n====\n").collect();
    if parts.len() != cases.len() {
        let message = html.split("<pre class=\"message\">").nth(1).and_then(|rest| rest.split("</main>").next());
        panic!("{}", noolara::support::strip_tags(message.unwrap_or(&html)));
    }
    let mut wrong = String::new();
    for ((source, expected), found) in cases.iter().zip(parts) {
        let found = without_token(found);
        if found != *expected {
            wrong += &format!("\n{source}\n  found:    {found}\n  expected: {expected}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The token for forms is another one each time.
fn without_token(html: &str) -> String {
    let token = regex::Regex::new(r#"(name="authenticity_token" value=)"[^"]*""#).unwrap();
    token.replace_all(html, r#"$1"TOKEN""#).into_owned()
}

#[tokio::test]
async fn links() {
    let author = Author { id: 3.into(), name: "Ada Lovelace".into() };
    let new = Post { title: "New".into(), ..Default::default() };
    let page = context! { post => post(), new, author, comment => Comment { id: 2.into(), ..Default::default() } };
    check(
        page,
        &[
            ("{{ post_path(post) }} {{ post_path(7) }} {{ post_url(post) }}", "/posts/7 /posts/7 http://localhost/posts/7"),
            (
                "{{ posts_path(page=2, tags=['a', 'b'], filter={'q': 'x y'}, empty=none) }}",
                "/posts?filter%5Bq%5D=x+y&amp;page=2&amp;tags%5B%5D=a&amp;tags%5B%5D=b",
            ),
            ("{{ post_path(post, anchor='comments', format='json') }}", "/posts/7.json#comments"),
            ("{{ link_to('Posts', posts_path(a=1, b=2), class='nav') }}", "<a href=\"/posts?a=1&amp;b=2\" class=\"nav\">Posts</a>"),
            ("{{ link_to(post.title, post) }}", "<a href=\"/posts/7\">Tea &amp; &lt;Cake&gt;</a>"),
            ("{{ link_to('New', new) }}", "<a href=\"/posts\">New</a>"),
            ("{{ link_to('Admin', ['admin', post]) }}", "<a href=\"/admin/posts/7\">Admin</a>"),
            ("{{ link_to('Edit', ['edit', post]) }}", "<a href=\"/posts/7/edit\">Edit</a>"),
            ("{{ link_to('All', [post, 'comments']) }}", "<a href=\"/posts/7/comments\">All</a>"),
            ("{{ link_to('One', [post, comment]) }}", "<a href=\"/posts/7/comments/2\">One</a>"),
            ("{% call link_to(post, id='card') %}<b>{{ post.id }}</b>{% endcall %}", "<a href=\"/posts/7\" id=\"card\"><b>7</b></a>"),
            (
                "{{ link_to('Delete', post, method='delete', confirm='Sure?') }}",
                "<a href=\"/posts/7\" data-turbo-method=\"delete\" rel=\"nofollow\" data-turbo-confirm=\"Sure?\">Delete</a>",
            ),
            ("{{ link_to_if(false, 'A', post) }}|{{ link_to_unless(false, 'A', post) }}", "A|<a href=\"/posts/7\">A</a>"),
            ("{{ link_to_unless_current('Here', post) }}|{{ link_to_unless_current('Posts', posts_path()) }}", "Here|<a href=\"/posts\">Posts</a>"),
            (
                "{{ current_page(post) }} {{ current_page('/posts/7?page=2') }} {{ current_page('/posts/7?page=3') }} {{ current_page(post_url(post)) }} {{ current_page('/posts') }}",
                "true true false true false",
            ),
            ("{{ back_url() }} {{ url_for(post, only_path=false) }}", "http://localhost/posts?page=1 http://localhost/posts/7"),
            (
                "{{ mail_to('a@b.com', 'Write', subject='Tea & cake', cc='c@d.com', class='mail') }}",
                "<a href=\"mailto:a@b.com?subject=Tea%20%26%20cake&amp;cc=c@d.com\" class=\"mail\">Write</a>",
            ),
            ("{{ mail_to('a@b.com') }}", "<a href=\"mailto:a@b.com\">a@b.com</a>"),
            ("{{ phone_to('5551234567', country_code=1) }}", "<a href=\"tel:+15551234567\">5551234567</a>"),
            ("{{ sms_to('555', 'Text', body='Hi!') }}", "<a href=\"sms:555?body=Hi%21\">Text</a>"),
            (
                "{{ button_to('Delete', post, method='delete', confirm='Sure?', class='red', params={'a': 1}) }}",
                "<form class=\"button_to\" method=\"post\" action=\"/posts/7\" data-turbo-confirm=\"Sure?\">\
                 <input type=\"hidden\" name=\"_method\" value=\"delete\" autocomplete=\"off\">\
                 <button type=\"submit\" class=\"red\">Delete</button>\
                 <input type=\"hidden\" name=\"authenticity_token\" value=\"TOKEN\" autocomplete=\"off\">\
                 <input type=\"hidden\" name=\"a\" value=\"1\" autocomplete=\"off\"></form>",
            ),
            (
                "{{ button_to('Search', posts_path(), method='get', form={'data-x': 'y'}, form_class='f') }}",
                "<form class=\"f\" method=\"get\" action=\"/posts\" data-x=\"y\"><button type=\"submit\">Search</button></form>",
            ),
            ("{{ author_path(author) }} {{ link_to(author.name, author) }}", "/authors/3 <a href=\"/authors/3\">Ada Lovelace</a>"),
        ],
    )
    .await;
}

#[tokio::test]
async fn tags_and_classes() {
    let cases = [
        (
            "{{ tag.p('Tea & cake', class='lead') }}{{ tag('br') }}{{ tag.my_card() }}",
            "<p class=\"lead\">Tea &amp; cake</p><br><my-card></my-card>",
        ),
        (
            "{% call tag.div(id='a', data={'controller': 'menu', 'open': true, 'items': [1, 2]}) %}<b>x</b>{% endcall %}",
            "<div data-controller=\"menu\" data-items=\"[1,2]\" data-open=\"true\" id=\"a\"><b>x</b></div>",
        ),
        (
            "{{ tag.input(type='text', required=true, disabled=false, value=none, title='\"') }}",
            "<input required title=\"&quot;\" type=\"text\">",
        ),
        (
            "{{ tag.a('x', href='/?a=1&b=2', aria={'label': 'Close', 'expanded': false}) }}",
            "<a aria-expanded=\"false\" aria-label=\"Close\" href=\"/?a=1&amp;b=2\">x</a>",
        ),
        (
            "{{ tag.p('x', class=['a', {'b': true, 'c': false}, none, ['d', 'a']]) }} {{ class_names('a b', {'c': 1}) }}",
            "<p class=\"a b d\">x</p> a b c",
        ),
        ("<input {{ tag.attributes(type='text', autofocus=true) }}>", "<input autofocus type=\"text\">"),
        (
            "{{ tag.div('x', draggable=true, hidden=true, **{'x-on:click': 'open = 1'}) }}",
            "<div draggable=\"true\" hidden x-on:click=\"open = 1\">x</div>",
        ),
        (
            "{{ tag.span(tag.b('x')) }} {{ tag.span('<b>' | safe) }} {{ tag.span(5) }}{{ tag.span(none) }}",
            "<span><b>x</b></span> <span><b></span> <span>5</span><span></span>",
        ),
        (
            "{{ dom_id(post) }} {{ dom_id(post, 'edit') }} {{ dom_id(new) }} {{ dom_id(new, 'form') }} {{ dom_class(post) }} {{ dom_class(post, 'edit') }}",
            "post_7 edit_post_7 new_post form_post post edit_post",
        ),
        ("{{ post.published }} {{ post.body }}|{{ post.title }}", "false |Tea &amp; &lt;Cake&gt;"),
        ("{{ safe_join(['<', tag.b('x')], ', ') }} {{ raw('<i>') }}", "&lt;, <b>x</b> <i>"),
    ];
    check(context! { post => post(), new => Post::default() }, &cases).await;
}

#[tokio::test]
async fn assets() {
    let cases = [
        (
            "{{ asset_path('logo.png') }} {{ image_url('logo.png') }} {{ stylesheet_path('print') }}",
            "/assets/logo.png http://localhost/assets/logo.png /assets/print.css",
        ),
        (
            "{{ stylesheet_link_tag('application', 'https://cdn.com/a.css', media='all') }}",
            "<link rel=\"stylesheet\" href=\"/assets/application.css\" media=\"all\">\n<link rel=\"stylesheet\" href=\"https://cdn.com/a.css\" media=\"all\">",
        ),
        ("{{ javascript_include_tag('chart.min', defer=true) }}", "<script src=\"/assets/chart.min.js\" defer></script>"),
        (
            "{{ image_tag('logo.png', alt='Logo', size='20x10', srcset={'logo@2x.png': '2x'}) }}",
            "<img src=\"/assets/logo.png\" width=\"20\" height=\"10\" srcset=\"/assets/logo@2x.png 2x\" alt=\"Logo\">",
        ),
        ("{{ image_tag('/logo.png') }}", "<img src=\"/logo.png\">"),
        (
            "{{ picture_tag('a.webp', 'a.jpg', image={'alt': 'A'}) }}",
            "<picture><source srcset=\"/assets/a.webp\" type=\"image/webp\"><img src=\"/assets/a.jpg\" alt=\"A\"></picture>",
        ),
        (
            "{{ video_tag('a.mp4', controls=true, poster='a.jpg', size=16) }}",
            "<video width=\"16\" height=\"16\" poster=\"/assets/a.jpg\" src=\"/assets/a.mp4\" controls></video>",
        ),
        (
            "{{ audio_tag('a.ogg', 'a.mp3') }}",
            "<audio><source src=\"/assets/a.ogg\" type=\"audio/ogg\"><source src=\"/assets/a.mp3\" type=\"audio/mpeg\"></audio>",
        ),
        ("{{ favicon_link_tag('icon.svg') }}", "<link rel=\"icon\" href=\"/assets/icon.svg\" type=\"image/svg+xml\">"),
        (
            "{{ preload_link_tag('inter.woff2') }}",
            "<link rel=\"preload\" href=\"/assets/inter.woff2\" as=\"font\" type=\"font/woff2\" crossorigin=\"anonymous\">",
        ),
        (
            "{{ auto_discovery_link_tag('rss', posts_path(format='rss'), title='Posts') }}",
            "<link rel=\"alternate\" type=\"application/rss+xml\" title=\"Posts\" href=\"/posts.rss\">",
        ),
        ("{% call javascript_tag() %}a('</script>'){% endcall %}", "<script>a('<\\/script>')</script>"),
        ("{{ csp_meta_tag() }}|{{ javascript_tag('x', nonce=true) }}", "|<script>x</script>"),
    ];
    check(context! {}, &cases).await;
}

const START: &str = "<form action=\"/posts/7\" accept-charset=\"UTF-8\" method=\"post\">\
                     <input type=\"hidden\" name=\"_method\" value=\"patch\" autocomplete=\"off\">\
                     <input type=\"hidden\" name=\"authenticity_token\" value=\"TOKEN\" autocomplete=\"off\">";

#[tokio::test]
async fn forms() {
    let mut post = post();
    post.status = Some("draft".into());
    post.published = true;
    post.price = Some("12.50".parse().unwrap());
    post.body = Some("\nTwo & \"lines\"\n</textarea>".into());
    let new = Post::default();
    let start = |rest: &str| format!("{START}{rest}</form>");
    let title = "<input type=\"text\" name=\"post[title]\" id=\"post_title\" value=\"Tea &amp; &lt;Cake&gt;\">";
    let whole = start(title);
    let search = "<form action=\"/posts\" accept-charset=\"UTF-8\" method=\"get\" class=\"search\"><input type=\"search\" name=\"q\" id=\"q\"></form>";
    let plain = "<form action=\"/posts\" accept-charset=\"UTF-8\" method=\"get\"><button></button></form>";
    let files = START.replace("method=\"post\">", "method=\"post\" enctype=\"multipart/form-data\">")
        + "<input type=\"file\" name=\"post[images][]\" id=\"post_images\" accept=\"image/*\" multiple></form>";
    let cases = [
        ("{% call(f) form_with(model=post) %}{{ f.text_field('title') }}{% endcall %}", whole.as_str()),
        ("{% set f = form_with(model=post) %}{{ f.start() }}{{ f.text_field('title') }}{{ f.end() }}", whole.as_str()),
        ("{% call(f) form_with(url=posts_path(), method='get', class='search') %}{{ f.search_field('q') }}{% endcall %}", search),
        // Those who don't need the builder don't have to name it.
        ("{% call form_with(url=posts_path(), method='get') %}<button></button>{% endcall %}", plain),
        ("{% call(f) form_with(model=post) %}{{ f.file_field('images', multiple=true, accept='image/*') }}{% endcall %}", files.as_str()),
        (
            "{% call(f) form_with(model=new, id='new', data={'turbo': false}, authenticity_token=false) %}{{ f.submit() }}{% endcall %}",
            "<form action=\"/posts\" accept-charset=\"UTF-8\" method=\"post\" data-turbo=\"false\" id=\"new\"><input type=\"submit\" name=\"commit\" value=\"Create Post\"></form>",
        ),
        (
            "{% call(f) form_with(model=['admin', post], scope='entry', namespace='x') %}{{ f.label('title') }}{{ f.color_field('title', value='#fff') }}{% endcall %}",
            &start("<label for=\"x_entry_title\">Title</label><input type=\"color\" name=\"entry[title]\" id=\"x_entry_title\" value=\"#fff\">").replace("/posts/7", "/admin/posts/7"),
        ),
        ("{% set f = form_with(model=post) %}{{ f.object.id }} {{ f.object_name }} {{ f.field_name('tag_ids', multiple=true) }} {{ f.field_id('a[b]') }}", "7 post post[tag_ids][] post_a_b"),
        ("{{ f.label('starts_at', class='c') }}", ""),
    ];
    check(context! { post, new }, &cases[..7]).await;

    let with_form = |cases: &[(&str, &str)]| {
        let mut all: Vec<(String, String)> = cases.iter().map(|(source, html)| (source.to_string(), html.to_string())).collect();
        all[0].0 = format!("{{% set f = form_with(model=post) %}}{}", all[0].0);
        all
    };
    let fields = with_form(&[
        ("{{ f.label('starts_at', class='c') }}", "<label for=\"post_starts_at\" class=\"c\">Starts at</label>"),
        (
            "{{ f.label('title', 'The <title>') }}{% call f.label('title') %}<b>T</b>{% endcall %}",
            "<label for=\"post_title\">The &lt;title&gt;</label><label for=\"post_title\"><b>T</b></label>",
        ),
        (
            "{{ f.text_area('body', rows=3, size='40x5') }}",
            "<textarea name=\"post[body]\" id=\"post_body\" cols=\"40\" rows=\"3\">\n\nTwo &amp; &quot;lines&quot;\n&lt;/textarea&gt;</textarea>",
        ),
        (
            "{{ f.password_field('title') }}{{ f.email_field('body', value='a@b.com', placeholder=true) }}",
            "<input type=\"password\" name=\"post[title]\" id=\"post_title\"><input type=\"email\" name=\"post[body]\" id=\"post_body\" value=\"a@b.com\" placeholder=\"Body\">",
        ),
        (
            "{{ f.number_field('price', step=0.5, within=[1, 20]) }}",
            "<input type=\"number\" name=\"post[price]\" id=\"post_price\" value=\"12.50\" min=\"1\" max=\"20\" step=\"0.5\">",
        ),
        (
            "{{ f.datetime_field('starts_at') }}{{ f.date_field('starts_at') }}",
            "<input type=\"datetime-local\" name=\"post[starts_at]\" id=\"post_starts_at\" value=\"2026-12-22T10:15\"><input type=\"date\" name=\"post[starts_at]\" id=\"post_starts_at\" value=\"2026-12-22\">",
        ),
        (
            "{{ f.time_field('starts_at', value='10:15:30') }}{{ f.month_field('released_on') }}{{ f.week_field('released_on', min=post.starts_at) }}",
            "<input type=\"time\" name=\"post[starts_at]\" id=\"post_starts_at\" value=\"10:15:30\"><input type=\"month\" name=\"post[released_on]\" id=\"post_released_on\" value=\"2026-03\"><input type=\"week\" name=\"post[released_on]\" id=\"post_released_on\" value=\"2026-W09\" min=\"2026-W52\">",
        ),
        (
            "{{ f.hidden_field('published') }}",
            "<input type=\"hidden\" name=\"post[published]\" id=\"post_published\" value=\"true\" autocomplete=\"off\">",
        ),
        (
            "{{ f.check_box('published', class='c') }}",
            "<input type=\"hidden\" name=\"post[published]\" value=\"0\" autocomplete=\"off\"><input type=\"checkbox\" name=\"post[published]\" id=\"post_published\" value=\"1\" checked class=\"c\">",
        ),
        (
            "{{ f.check_box('status', 'draft', 'final', disabled=true) }}",
            "<input type=\"hidden\" name=\"post[status]\" value=\"final\" autocomplete=\"off\" disabled><input type=\"checkbox\" name=\"post[status]\" id=\"post_status\" value=\"draft\" checked disabled>",
        ),
        (
            "{{ f.radio_button('status', 'draft') }}{{ f.radio_button('status', 'Two words.') }}{{ f.label('status', value='draft') }}",
            "<input type=\"radio\" name=\"post[status]\" id=\"post_status_draft\" value=\"draft\" checked><input type=\"radio\" name=\"post[status]\" id=\"post_status_two_words_\" value=\"Two words.\"><label for=\"post_status_draft\">Draft</label>",
        ),
        (
            "{{ f.submit() }}{{ f.submit('Go', name='go', class='c') }}{{ f.button('Save') }}{% call f.button(value='1') %}<b>B</b>{% endcall %}",
            "<input type=\"submit\" name=\"commit\" value=\"Update Post\"><input type=\"submit\" name=\"go\" value=\"Go\" class=\"c\"><button name=\"button\" type=\"submit\">Save</button><button name=\"button\" type=\"submit\" value=\"1\"><b>B</b></button>",
        ),
        ("{{ f.error_messages() }}{{ f.error_for('title') }}{{ f.errors_for('title') }}", "[]"),
    ]);
    let fields: Vec<(&str, &str)> = fields.iter().map(|(source, html)| (source.as_str(), html.as_str())).collect();
    let mut post = self::post();
    post.status = Some("draft".into());
    post.published = true;
    post.price = Some("12.50".parse().unwrap());
    post.body = Some("\nTwo & \"lines\"\n</textarea>".into());
    check(context! { post }, &fields).await;
}

/// `<select>` for a piece of a date or time of a post.
fn piece(attribute: &str, id: &str, label: &str, blank: &str, choices: &[(String, String)], chosen: &str) -> String {
    let selected = |value: &str| if value == chosen { " selected" } else { "" };
    let options = choices.iter().map(|(value, text)| format!("<option value=\"{value}\"{}>{text}</option>", selected(value)));
    let options: String = options.collect();
    format!("<select name=\"post[{attribute}]\" id=\"post_{id}\" aria-label=\"{label}\">{blank}{options}</select>")
}

#[tokio::test]
async fn dates_piece_by_piece() {
    let numbers = |numbers: &[u32]| numbers.iter().map(|n| (n.to_string(), n.to_string())).collect::<Vec<_>>();
    let digits = |numbers: &[u32]| numbers.iter().map(|n| (format!("{n:02}"), format!("{n:02}"))).collect::<Vec<_>>();
    let range = |start: u32, end: u32| (start..=end).collect::<Vec<_>>();
    let names = "January February March April May June July August September October November December";
    let months: Vec<_> = names.split(' ').enumerate().map(|(i, name)| ((i + 1).to_string(), name.to_string())).collect();
    let days = numbers(&range(1, 31));

    // The label leads to the first of them.
    let date = [
        "<label for=\"post_released_on\">Released on</label>".to_string(),
        piece("released_on(1i)", "released_on", "Released on: Year", "", &numbers(&range(2021, 2031)), "2026"),
        "\n".into(),
        piece("released_on(2i)", "released_on_2i", "Released on: Month", "", &months, "3"),
        "\n".into(),
        piece("released_on(3i)", "released_on_3i", "Released on: Day", "", &days, "1"),
    ];
    let hidden = |name: &str, value: &str| format!("<input type=\"hidden\" name=\"{name}\" value=\"{value}\" autocomplete=\"off\">");
    let day = [("1d", "2026"), ("2d", "12"), ("3d", "22")];
    let day: String = day.iter().map(|(number, value)| hidden(&format!("post[starts_at({number})]"), value)).collect();
    let short_months: Vec<_> = months.iter().map(|(number, name)| (number.clone(), format!("{number} - {}", &name[..3]))).collect();
    let hours: Vec<_> = [(9, "09 am"), (10, "10 am"), (11, "11 am"), (12, "12 pm"), (13, "01 pm")]
        .map(|(n, text)| (format!("{n:02}"), text.to_string()))
        .into();
    let time = [
        day,
        piece("starts_at(4i)", "starts_at", "Starts at: Hour", "", &hours, "10"),
        " : ".into(),
        // It was at 10:15.
        piece("starts_at(5i)", "starts_at_5i", "Starts at: Minute", "", &digits(&[0, 10, 15, 20, 30, 40, 50]), "15"),
    ];
    // Nobody has chosen anything here.
    let prompt = |text: &str| format!("<option value=\"\">{text}</option>");
    let month = [
        hidden("from(3d)", "1"),
        piece("from(2i)", "from", "From: Month", &prompt("Month"), &short_months, ""),
        "/".into(),
        piece("from(1i)", "from_1i", "From: Year", &prompt("Which?"), &numbers(&[2027, 2026, 2025]), ""),
    ];
    let month = month.concat().replace("post[from(2i)]", "from(2i)").replace("post[from(1i)]", "from(1i)").replace("post_from", "from");
    let cases = [
        ("{{ f.label('released_on') }}{{ f.date_select('released_on') }}", date.concat()),
        ("{{ f.time_select('starts_at', start_hour=9, end_hour=13, minute_step=10, ampm=true) }}", time.concat()),
        (
            "{{ date_select_tag('from', none, order=['month', 'year'], start_year=2027, end_year=2025, use_short_month=true, \
             add_month_numbers=true, date_separator='/', prompt={'month': 'Month', 'year': 'Which?'}) }}",
            month,
        ),
    ];
    let cases: Vec<(&str, &str)> = cases.iter().map(|(source, html)| (*source, html.as_str())).collect();
    let mut post = self::post();
    post.starts_at = Some("2026-12-22T10:15:00Z".parse().unwrap());
    check_fields(context! { post }, &cases).await;

    // Today, if there is no empty choice. What isn't among the choices is added, or saving the
    // form would change it.
    let shown = render("{{ datetime_select_tag('t', none, include_seconds=true) }}", context! {}).await;
    let chosen: Vec<&str> = shown.split(" selected>").skip(1).map(|rest| rest.split('<').next().unwrap()).collect();
    let now = Utc::now();
    assert_eq!((chosen.len(), chosen[0]), (6, now.format("%Y").to_string().as_str()), "{shown}");
    assert!(shown.contains("</select> — <select name=\"t(4i)\"") && !shown.contains("hidden"), "{shown}");
    let shown =
        render("{{ date_select_tag('t', '1994-05-31', start_year=2020, end_year=2021, class='c', required=true) }}", context! {}).await;
    let years = "<option value=\"1994\" selected>1994</option><option value=\"2020\">2020</option><option value=\"2021\">2021</option>";
    assert!(shown.contains(years) && shown.matches(" class=\"c\" required").count() == 3, "{shown}");
    let shown = render("{{ time_select_tag('t', '10:30', ignore_date=true) }}", context! {}).await;
    assert!(shown.starts_with("<select name=\"t(4i)\"") && shown.contains("<option value=\"30\" selected>"), "{shown}");
}

/// Fields of `post` by themselves. The variable `f` is there for all of them.
async fn check_fields(page: Data, cases: &[(&str, &str)]) {
    let mut cases: Vec<(String, &str)> = cases.iter().map(|(source, html)| (source.to_string(), *html)).collect();
    cases[0].0.insert_str(0, "{% set f = form_with(model=post) %}");
    let cases: Vec<(&str, &str)> = cases.iter().map(|(source, html)| (source.as_str(), *html)).collect();
    check(page, &cases).await;
}

#[tokio::test]
async fn choices() {
    let mut post = post();
    post.status = Some("draft".into());
    post.author_id = Some(3);
    post.tags = vec![Tag { id: 2.into(), name: "tea".into() }].into();
    let authors: Vec<Author> = [(3, "Ada"), (4, "Bob <b>")].map(|(id, name)| Author { id: id.into(), name: name.into() }).into();
    let tags: Vec<Tag> = [(1, "cake"), (2, "tea")].map(|(id, name)| Tag { id: id.into(), name: name.into() }).into();
    let countries = vec![context! { name => "Europe", cities => vec![context! { id => 1, name => "Oslo" }] }];
    let page = context! { post, authors, tags, countries };
    let cases = [
        (
            "{{ f.select('status', ['draft', 'final']) }}",
            "<select name=\"post[status]\" id=\"post_status\"><option value=\"draft\" selected>draft</option><option value=\"final\">final</option></select>",
        ),
        (
            "{{ f.select('body', [['Yes', 1], ['No', 0, {'data-x': 'y'}]], prompt='Choose', include_blank=true, disabled=[0], class='c') }}",
            "<select name=\"post[body]\" id=\"post_body\" class=\"c\"><option value=\"\" label=\" \"></option><option value=\"\">Choose</option>\
             <option value=\"1\">Yes</option><option value=\"0\" disabled data-x=\"y\">No</option></select>",
        ),
        (
            "{{ f.select('status', {'Open': ['draft'], 'Done': {'Final': 'final'}}, selected='final') }}",
            "<select name=\"post[status]\" id=\"post_status\"><optgroup label=\"Done\"><option value=\"final\" selected>Final</option></optgroup>\
             <optgroup label=\"Open\"><option value=\"draft\">draft</option></optgroup></select>",
        ),
        (
            "{{ f.collection_select('author_id', authors, 'id', 'name', prompt=true) }}",
            "<select name=\"post[author_id]\" id=\"post_author_id\"><option value=\"3\" selected>Ada</option><option value=\"4\">Bob &lt;b&gt;</option></select>",
        ),
        (
            "{{ f.collection_select('tag_ids', tags, 'id', 'name', multiple=true) }}",
            "<input type=\"hidden\" name=\"post[tag_ids][]\" value=\"\" autocomplete=\"off\"><select name=\"post[tag_ids][]\" id=\"post_tag_ids\" multiple>\
             <option value=\"1\">cake</option><option value=\"2\" selected>tea</option></select>",
        ),
        (
            "{{ f.collection_check_boxes('tag_ids', tags, 'id', 'name') }}",
            "<input type=\"hidden\" name=\"post[tag_ids][]\" value=\"\" autocomplete=\"off\">\
             <input type=\"checkbox\" name=\"post[tag_ids][]\" id=\"post_tag_ids_1\" value=\"1\"><label for=\"post_tag_ids_1\">cake</label>\
             <input type=\"checkbox\" name=\"post[tag_ids][]\" id=\"post_tag_ids_2\" value=\"2\" checked><label for=\"post_tag_ids_2\">tea</label>",
        ),
        (
            "{% call(b) f.collection_radio_buttons('author_id', authors, 'id', 'name', include_hidden=false) %}\
             {% call b.label(class='l') %}{{ b.radio_button() }} {{ b.text }}{{ b.object.id }}{{ b.value }}{% endcall %}{% endcall %}",
            "<label for=\"post_author_id_3\" class=\"l\"><input type=\"radio\" name=\"post[author_id]\" id=\"post_author_id_3\" value=\"3\" checked> Ada33</label>\
             <label for=\"post_author_id_4\" class=\"l\"><input type=\"radio\" name=\"post[author_id]\" id=\"post_author_id_4\" value=\"4\"> Bob &lt;b&gt;44</label>",
        ),
        (
            "{{ f.grouped_collection_select('body', countries, 'cities', 'name', 'id', 'name', required=true) }}",
            "<select name=\"post[body]\" id=\"post_body\" required><option value=\"\" label=\" \"></option><optgroup label=\"Europe\"><option value=\"1\">Oslo</option></optgroup></select>",
        ),
        (
            "{{ select_tag('day', options_for_select(['a', 'b'], 'b'), include_blank='None') }}",
            "<select name=\"day\" id=\"day\"><option value=\"\">None</option><option value=\"a\">a</option><option value=\"b\" selected>b</option></select>",
        ),
        (
            "{{ options_from_collection_for_select(authors, 'id', 'name', 4) }}{% call f.select('body') %}<option>x</option>{% endcall %}",
            "<option value=\"3\">Ada</option><option value=\"4\" selected>Bob &lt;b&gt;</option><select name=\"post[body]\" id=\"post_body\"><option>x</option></select>",
        ),
        (
            "{{ text_field_tag('q', 'a\"b', class='c') }}{{ check_box_tag('ok[]', 'yes', true) }}{{ radio_button_tag('r', 'x') }}{{ text_area_tag('t') }}",
            "<input type=\"text\" name=\"q\" id=\"q\" value=\"a&quot;b\" class=\"c\"><input type=\"checkbox\" name=\"ok[]\" id=\"ok\" value=\"yes\" checked>\
             <input type=\"radio\" name=\"r\" id=\"r_x\" value=\"x\"><textarea name=\"t\" id=\"t\">\n</textarea>",
        ),
        (
            "{{ label_tag('user_name') }}{{ submit_tag('Go') }}{{ button_tag('Go') }}{% call field_set_tag('Who') %}x{% endcall %}",
            "<label for=\"user_name\">User name</label><input type=\"submit\" name=\"commit\" value=\"Go\"><button name=\"button\" type=\"submit\">Go</button><fieldset><legend>Who</legend>x</fieldset>",
        ),
    ];
    check_fields(page, &cases).await;
}

#[tokio::test]
async fn nested_fields() {
    let mut post = post();
    post.author = Author { id: 3.into(), name: "Ada".into() }.into();
    post.comments =
        vec![Comment { id: 5.into(), body: "One".into(), post_id: 7 }, Comment { body: "New".into(), ..Default::default() }].into();
    let input = |i: u8, value: &str| {
        format!(
            "<input type=\"text\" name=\"post[comments_attributes][{i}][body]\" id=\"post_comments_attributes_{i}_body\" value=\"{value}\">"
        )
    };
    let id = "<input type=\"hidden\" name=\"post[comments_attributes][0][id]\" id=\"post_comments_attributes_0_id\" value=\"5\" autocomplete=\"off\">";
    let all = format!("{}{id}{}", input(0, "One"), input(1, "New"));
    let marked = "<input type=\"hidden\" name=\"post[comments_attributes][0][_destroy]\" value=\"0\" autocomplete=\"off\">\
                  <input type=\"checkbox\" name=\"post[comments_attributes][0][_destroy]\" id=\"post_comments_attributes_0__destroy\" value=\"1\">";
    let cases = [
        ("{% call(c) f.fields_for('comments') %}{{ c.text_field('body') }}{% endcall %}", all.as_str()),
        ("{% for c in f.fields_for('comments') %}{{ c.text_field('body') }}{{ c.hidden_id() }}{% endfor %}", all.as_str()),
        ("{% set c = f.fields_for('comments')[0] %}{{ c.check_box('_destroy') }}", marked),
        (
            "{% call(c) f.fields_for('comments', {}, child_index='NEW') %}{{ c.text_field('body') }}{{ c.index }}{% endcall %}",
            "<input type=\"text\" name=\"post[comments_attributes][NEW][body]\" id=\"post_comments_attributes_NEW_body\">NEW",
        ),
        (
            "{% call(a) f.fields_for('author') %}{{ a.label('name') }}{{ a.text_field('name') }}{% endcall %}",
            "<label for=\"post_author_attributes_name\">Name</label><input type=\"text\" name=\"post[author_attributes][name]\" id=\"post_author_attributes_name\" value=\"Ada\">\
             <input type=\"hidden\" name=\"post[author_attributes][id]\" id=\"post_author_attributes_id\" value=\"3\" autocomplete=\"off\">",
        ),
        (
            "{% call(s) f.fields_for('settings', {'color': 'red'}) %}{{ s.text_field('color') }}{% endcall %}",
            "<input type=\"text\" name=\"post[settings][color]\" id=\"post_settings_color\" value=\"red\">",
        ),
    ];
    check_fields(context! { post }, &cases).await;
    let no_tags = [("{% call(t) f.fields_for('tags') %}{{ t.text_field('name') }}{% endcall %}", "")];
    check_fields(context! { post => Post::default() }, &no_tags).await;
}

/// A template can't load anything, so it has to be told what is missing.
#[tokio::test]
async fn associations_that_are_not_loaded() {
    let message = |field: &str| format!("`{field}` of a post isn't loaded: add `.includes(\"{field}\")` to the query");
    let page = || context! { post => post() };
    let author = Author { id: 1.into(), name: "Ada".into() };
    let site = async |template: &str, change: fn(Application) -> Application| {
        let page = context! { post => post(), author => author };
        Site::new(&[("page.html", template)], page, change).await.get("/posts/7").await
    };
    for (template, field) in [
        ("{{ post.author.name }}", "author"),
        ("{{ post.author }}", "author"),
        ("{% if post.author == author %}{% endif %}", "author"),
        ("{% if post.comments %}yes{% else %}no{% endif %}", "comments"),
        ("{{ 'no' if not post.comments }}", "comments"),
        ("{% for comment in post.comments %}{% endfor %}", "comments"),
        ("{{ post.comments | length }}", "comments"),
        ("{{ post.comments | map(attribute='body') | join }}", "comments"),
        ("{{ render(post.comments) }}", "comments"),
        ("{{ render('comment', collection=post.comments) }}", "comments"),
        ("{{ link_to('Ada', post.author) }}", "author"),
        ("{{ options_from_collection_for_select(post.tags, 'id', 'name') }}", "tags"),
        ("{% call(f) form_with(model=post) %}{% call(t) f.fields_for('tags') %}{% endcall %}{% endcall %}", "tags"),
        ("{% call(f) form_with(model=post) %}{{ f.collection_check_boxes('tag_ids', [], 'id', 'name') }}{% endcall %}", "tags"),
    ] {
        let shown = site(template, |app| app).await.assert_status(500).body;
        assert!(noolara::support::strip_tags(&shown).contains(&message(field)), "{template}\n{shown}");
    }
    // In production a question has an answer, though maybe not the right one.
    let lenient = |app: Application| app.configure(|config| config.views.strict_loading = false);
    assert_eq!(site("{% if post.comments %}yes{% else %}no{% endif %}", lenient).await.assert_ok().body, "no");
    site("{{ post.comments | length }}", lenient).await.assert_status(500);

    // A new record has nothing that could be loaded, and JSON only has what is there.
    let new = context! { post => Post::default() };
    assert_eq!(render("{% if post.comments %}yes{% endif %}{% for tag in post.tags %}{{ tag.name }}{% endfor %}", new).await, "");
    let json: serde_json::Value = serde_json::from_str(&render("{{ post | tojson }}", page()).await).unwrap();
    assert!(json["title"] == "Tea & <Cake>" && json.get("comments").is_none() && json.get("author").is_none(), "{json}");
}

const TABLES: &str = "
    CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
    CREATE TABLE posts (
        id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT, status TEXT, published BOOLEAN NOT NULL DEFAULT 0, price TEXT,
        starts_at TEXT, released_on TEXT, author_id INTEGER, updated_at TEXT
    );
    CREATE TABLE comments (id INTEGER PRIMARY KEY, body TEXT NOT NULL, post_id INTEGER NOT NULL);
    CREATE TABLE tags (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
    CREATE TABLE posts_tags (post_id INTEGER NOT NULL, tag_id INTEGER NOT NULL);
    INSERT INTO tags (id, name) VALUES (1, 'cake'), (2, 'tea'), (3, 'jam');
";

/// What the visitor sees again after sending something wrong.
#[tokio::test]
async fn forms_with_errors() {
    let db = noolara::record::Db::memory().await.unwrap();
    db.execute_batch(TABLES).await.unwrap();
    let mut post = Post { title: "Tea".into(), ..Default::default() };
    post.comments.push(Comment { body: "One".into(), ..Default::default() });
    post.comments.push(Comment { body: "Two".into(), ..Default::default() });
    post.save(&db).await.unwrap();
    post.update(&db, &Params::from_value(json!({ "tag_ids": [2] }))).await.unwrap();

    let mut post = Post::query().includes("comments").includes("tags").find(&db, post.id.unwrap()).await.unwrap();
    let sent = json!({
        "title": "",
        "price": "12,5 lira",
        "tag_ids": ["", "1", "3"],
        "comments_attributes": { "0": { "id": "1", "body": "One", "_destroy": "1" }, "1": { "id": "2", "body": "" }, "2": { "body": "Three" } },
    });
    let failure = post.update(&db, &Params::from_value(sent)).await.unwrap_err();
    let errors = failure.validation_errors().unwrap();
    let tags = Tag::query().order("id").all(&db).await.unwrap();
    let wrong = |html: &str| format!("<div class=\"field_with_errors\">{html}</div>");
    let body = |i: u8, value: &str| {
        format!("<input type=\"text\" name=\"post[comments_attributes][{i}][body]\" id=\"post_comments_attributes_{i}_body\"{value}>")
    };
    let destroy = |i: u8, checked: &str| {
        let name = format!("post[comments_attributes][{i}][_destroy]");
        format!(
            "<input type=\"hidden\" name=\"{name}\" value=\"0\" autocomplete=\"off\">\
             <input type=\"checkbox\" name=\"{name}\" id=\"post_comments_attributes_{i}__destroy\" value=\"1\"{checked}>"
        )
    };
    let rows = [
        body(0, " value=\"One\"") + &destroy(0, " checked") + "||",
        wrong(&body(1, " value=\"\"")) + &destroy(1, "") + "|<span class=\"error\">Body can&#39;t be blank</span>|",
        body(2, " value=\"Three\"") + &destroy(2, "") + "||",
    ]
    .concat();
    let box_for = |id: u8, checked: &str| {
        format!("<input type=\"checkbox\" name=\"post[tag_ids][]\" id=\"post_tag_ids_{id}\" value=\"{id}\"{checked}>")
    };
    let boxes = box_for(1, " checked") + &box_for(2, "") + &box_for(3, " checked");
    let title = wrong("<label for=\"post_title\">Title</label>")
        + &wrong("<input type=\"text\" name=\"post[title]\" id=\"post_title\" value=\"\">")
        + "<em class=\"error\" id=\"e\">Title can&#39;t be blank</em>";
    let price = wrong("<input type=\"text\" name=\"post[price]\" id=\"post_price\" value=\"12,5 lira\">");
    let cases = [
        (
            "{{ f.label('title') }}{{ f.text_field('title') }}{{ f.error_for('title', class='error', id='e') | replace('span', 'em') | safe }}",
            title.as_str(),
        ),
        ("{{ f.text_field('price') }}", price.as_str()),
        (
            "{% call(c) f.fields_for('comments', include_id=false) %}{{ c.text_field('body') }}{{ c.check_box('_destroy') }}|{{ c.error_for('body') }}|{% endcall %}",
            rows.as_str(),
        ),
        (
            "{% call(b) f.collection_check_boxes('tag_ids', tags, 'id', 'name', include_hidden=false) %}{{ b.check_box() }}{% endcall %}",
            boxes.as_str(),
        ),
        (
            "{{ f.error_messages(class='errors') }}",
            "<div id=\"error_explanation\" class=\"errors\"><h2>3 errors prohibited this post from being saved:</h2>\
             <ul><li>Price is not a number</li><li>Title can&#39;t be blank</li><li>Comments body can&#39;t be blank</li></ul></div>",
        ),
        (
            "{{ f.errors_for('title') }} {{ errors.full_messages() | length }} {{ errors.count() }} {{ errors.any() }}",
            "[&quot;can&#39;t be blank&quot;] 3 3 true",
        ),
        (
            "{% for message in errors.full_messages() %}{{ message }};{% endfor %}",
            "Price is not a number;Title can&#39;t be blank;Comments body can&#39;t be blank;",
        ),
        (
            "{% call(f) form_with(model=post, errors={'title': ['is odd']}) %}{{ f.error_for('title') }}{% endcall %}",
            &format!("{}<span class=\"error\">Title is odd</span></form>", START.replace("/posts/7", "/posts/1")),
        ),
    ];
    check_fields(context! { post, errors, tags }, &cases).await;
}

#[tokio::test]
async fn partials() {
    let files = [
        (
            "page.html",
            "{% extends 'layouts/application.html' %}{% block content %}{{ render('head', title='Hi') }}\n\
             {{ render('posts/post', collection=posts, spacer_template='posts/line', class='c') }}\n\
             {{ render(posts) }}\n{{ render(posts[0], class='single') }}\n\
             {{ render('posts/post', object=posts[1], as='item', layout='card') }}\n\
             {% call render('card', object=5) %}body {{ posts | length }}{% endcall %}\n\
             {{ render([]) }}|{{ render('posts/post', collection=[]) or 'nothing' }}|{% for x in [1, 2] %}{{ render('n', x=x) }}{% endfor %}{% endblock %}",
        ),
        ("layouts/application.html", "<main>{% block content %}{% endblock %}</main>"),
        ("_head.html", "<h1>{{ title }}</h1>{{ posts | length }}"),
        ("_n.html", "{{ x }}"),
        ("_card.html", "<div>{{ yield }}{{ card }}</div>"),
        ("posts/_line.html", "<hr>"),
        (
            "posts/_post.html",
            "<p class=\"{{ class }}\">{{ (item or post).title }} {{ post_counter }}{{ ' first' if post_iteration.first }}</p>",
        ),
    ];
    let page = context! { posts => vec![post(), Post { id: 8.into(), title: "B".into(), ..Default::default() }] };
    let site = Site::new(&files, page, |app| app).await;
    let expected = "<main><h1>Hi</h1>2\n\
        <p class=\"c\">Tea &amp; &lt;Cake&gt; 0 first</p><hr><p class=\"c\">B 1</p>\n\
        <p class=\"\">Tea &amp; &lt;Cake&gt; 0 first</p><p class=\"\">B 1</p>\n<p class=\"single\">Tea &amp; &lt;Cake&gt; </p>\n\
        <div><p class=\"\">B </p></div>\n<div>body 25</div>\n|nothing|12</main>";
    assert_eq!(site.get("/posts/7").await.assert_ok().body, expected);

    // A partial that renders itself is a mistake, and must not take the server down.
    let files = [("page.html", "{{ render('loop') }}"), ("_loop.html", "{{ render('loop') }}")];
    let response = Site::new(&files, context! {}, |app| app).await.get("/posts/7").await.assert_status(500);
    response.assert_contains("does it render itself?");
}

#[tokio::test]
async fn blocks_and_cycles() {
    let cases = [
        (
            "{% call content_for('side') %}<b>1</b>{% endcall %}{{ content_for('side', '<2>') }}[{{ content_for('side') }}] {{ content_for('none') or 'nothing' }} {{ has_content_for('side') }} {{ has_content_for('none') }}",
            "[<b>1</b>&lt;2&gt;] nothing true false",
        ),
        (
            "{{ provide('title', 'A') }}{{ provide('title', 'B') }}{{ content_for('title') }}{{ content_for('title', 'C', flush=true) }}{{ content_for('title') }}",
            "ABC",
        ),
        (
            "{% for i in range(3) %}{{ cycle('odd', 'even') }}{{ cycle('a', 'b', 'c', name='x') }} {% endfor %}{{ current_cycle() }}{{ reset_cycle() }}{{ cycle('odd', 'even') }}",
            "odda evenb oddc oddodd",
        ),
        ("{% set x %}<i>{{ '<' }}</i>{% endset %}{{ x }}{{ x | length }}", "<i>&lt;</i>11"),
    ];
    check(context! {}, &cases).await;
}

#[tokio::test]
async fn text() {
    let cases = [
        (
            "{{ 'Once upon a time in a world' | truncate(17) }}|{{ 'Once upon a time in a world' | truncate(17, separator=' ') }}|{{ 'çok' | truncate(3) }}",
            "Once upon a ti...|Once upon a...|çok",
        ),
        ("{{ 'one two three' | truncate_words(2, omission=' …') }}|{{ '<b>' | truncate(9) }}", "one two …|&lt;b&gt;"),
        ("{{ simple_format('a <b>\r\nc\n\n\n d ', class='x') }}", "<p class=\"x\">a &lt;b&gt;\n<br>c</p>\n\n<p class=\"x\"> d </p>"),
        (
            "{{ highlight('Tea & cake, TEA', 'tea', class='hit') }}",
            "<mark class=\"hit\">Tea</mark> &amp; cake, <mark class=\"hit\">TEA</mark>",
        ),
        ("{{ highlight('<a href=\"/tea\">tea</a>' | safe, ['tea', ' ']) }}", "<a href=\"/tea\"><mark>tea</mark></a>"),
        ("{{ excerpt('This is a very beautiful morning', 'very', radius=5) }}|{{ excerpt('x', 'y') }}", "...is a very beau...|"),
        ("{{ word_wrap('Once upon a time', 8) }}", "Once\nupon a\ntime"),
        ("{{ '<p onclick=\"x\">a<script>b</script></p>' | sanitize }}{{ sanitize('<b>a</b><i>b</i>', tags=['b']) }}", "<p>a</p><b>a</b>b"),
        ("{{ strip_tags('<p>a &lt; b</p>') }}|{{ strip_links('<a href=\"/\"><b>x</b></a>') }}", "a &lt; b|<b>x</b>"),
        (
            "{{ ['a', 'b', '<c>'] | to_sentence }}|{{ to_sentence(['a', 'b']) }}|{{ to_sentence(['a', 'b', 'c'], last_word_connector=' or ') }}",
            "a, b, and &lt;c&gt;|a and b|a, b or c",
        ),
        ("{{ [tag.b('a'), '<'] | to_sentence }}", "<b>a</b> and &lt;"),
        (
            "{{ pluralize(1, 'person') }}, {{ pluralize(2, 'person') }}, {{ pluralize(none, 'ox', 'oxen') }}, {{ 3 | ordinalize }}",
            "1 person, 2 people, 0 oxen, 3rd",
        ),
        (
            "{{ 'blog_post' | humanize }} {{ 'blog post' | titleize }} {{ 'BlogPost' | underscore }} {{ 'Çok Güzel!' | parameterize }}",
            "Blog post Blog Post blog_post cok-guzel",
        ),
        ("<script>x = \"{{ '</script>\"' | j }}\"</script>", "<script>x = \"\\u003C/script\\u003E\\\"\"</script>"),
        ("{{ debug({'a': '<'}) }}", "<pre class=\"debug_dump\">{\n  &quot;a&quot;: &quot;&lt;&quot;\n}</pre>"),
    ];
    check(context! {}, &cases).await;
}

#[tokio::test]
async fn numbers_and_dates() {
    let (recent, old) = (Utc::now() - 3.minutes(), Utc::now() - 400.days());
    let page = context! { post => post(), price => "1234567.891".parse::<Decimal>().unwrap(), recent, old };
    let cases = [
        (
            "{{ number_to_currency(price) }} {{ price | currency('€') }} {{ number_to_currency(-5, precision=0, format='%n %u') }}",
            "$1,234,567.89 €1,234,567.89 -5 $",
        ),
        (
            "{{ price | delimiter }} {{ number_with_precision(price, 1) }} {{ 45.678 | number_to_percentage(1) }} {{ 1536 | human_size }}",
            "1,234,567.891 1234567.9 45.7% 1.5 KB",
        ),
        (
            "{{ number_to_human(price) }} {{ number_to_human_size(price, precision=2) }} {{ number_to_phone('5551234567', country_code=1) }}|{{ none | currency }}|",
            "1.23 Million 1.2 MB +1-555-123-4567||",
        ),
        (
            "{{ l(post.starts_at) }}|{{ l(post.released_on) }}|{{ l(post.released_on, 'long') }}|{{ l(post.starts_at, format='short') }}|{{ l(none) }}|",
            "Tue, 22 Dec 2026 10:15:00 +0000|2026-03-01|March 01, 2026|22 Dec 10:15||",
        ),
        (
            "{{ post.starts_at | strftime('%d.%m.%Y') }} {{ l(post.starts_at, '%A, %B') }} {{ l('10:15:30') }}",
            "22.12.2026 Tuesday, December 10:15",
        ),
        (
            "{{ time_ago_in_words(recent) }}|{{ old | time_ago }}|{{ distance_of_time_in_words(post.starts_at, '2026-12-22T10:15:20Z', include_seconds=true) }}",
            "3 minutes|about 1 year|half a minute",
        ),
        ("{{ time_tag(post.starts_at) }}", "<time datetime=\"2026-12-22T10:15:00Z\">December 22, 2026 10:15</time>"),
        ("{{ time_tag(post.released_on, 'spring', class='c') }}", "<time datetime=\"2026-03-01\" class=\"c\">spring</time>"),
    ];
    check(page, &cases).await;
}

fn turkish(app: Application) -> Application {
    let texts = json!({
        "activerecord": {
            "models": { "post": "Yazı" },
            "attributes": { "post": { "title": "Başlık", "status": { "draft": "Taslak" } } },
        },
        "helpers": { "placeholder": { "post": { "body": "İçerik…" } } },
        "page": {
            "hello_html": "<b>Merhaba</b> %{name}", "steps": ["Bir", "İki"], "count": { "one": "%{count} yazı", "other": "%{count} yazı var" },
        },
    });
    app.configure(|config| config.i18n.default_locale = "tr".into()).i18n(move |i18n| i18n.add_translations("tr", texts.clone()))
}

#[tokio::test]
async fn translations_that_change() {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, text: &str| {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("app/views/posts/index.html", "{{ t('.title') }}: {{ hello }}");
    write("config/locales/en.yml", "en: { hello: Hi, posts: { index: { title: Posts } } }");
    let mut config = Config::defaults(Environment::Development);
    (config.root, config.database.url) = (dir.path().into(), String::new());
    let routes = |r: &mut Router| {
        r.get("/posts", |c: Context| async move {
            c.fresh_when(&"always the same")?;
            c.render("posts/index", context! { hello => c.t("hello") })
        });
    };
    let client = TestClient::build(Application::with_config(config).routes(routes)).await.unwrap();
    let first = client.get("/posts").await.assert_ok();
    assert_eq!(first.body, "Posts: Hi");

    let again = || client.request(Request::new("GET", "/posts").with_header("if-none-match", first.header("etag").unwrap()));
    again().await.assert_status(304);
    write("config/locales/en.yml", "en: { hello: Good morning, posts: { index: { title: Articles } } }");
    assert_eq!(again().await.assert_ok().body, "Articles: Good morning");

    write("config/locales/tr.yml", "tr: { hello: ");
    client.get("/posts").await.assert_status(500).assert_contains("config/locales/tr.yml: ");
    write("config/locales/tr.yml", "tr: { hello: Merhaba }");
    client.get("/posts").await.assert_ok();
}

#[tokio::test]
async fn in_turkish() {
    let template = [
        "{{ t('.hello_html', name='<Ada>') }} {% for step in t('page.steps') %}{{ step }},{% endfor %} {{ t('.count', count=3) }} {{ t('.none', default='yok') }}",
        "{{ t('.missing_title') }}",
        "{{ number_to_currency(1234.5) }} {{ 1234567.891 | delimiter }} {{ 45.67 | number_to_percentage(1) }} {{ pluralize(2, 'yazı') }} {{ ['a', 'b', 'c'] | to_sentence }}",
        "{{ l(post.released_on, 'long') }} {{ l(post.starts_at, '%A %B') }} {{ distance_of_time_in_words(post.starts_at, '2026-12-25T10:15:00Z') }}",
        "{% set f = form_with(model=new) %}{{ f.label('title') }}{{ f.label('status', value='draft') }}{{ f.text_area('body', placeholder=true) }}",
        "{{ f.submit() }}{{ form_with(model=post).submit() }}{{ f.select('status', ['a'], prompt=true) }}",
        "{{ human_model_name('post') }} {{ human_attribute_name('post', 'title') }} {{ f.error_messages() }} {{ locale }}",
    ];
    let show = |c: Context| async move {
        let mut new = Post::default();
        let errors = new.validate_record(&noolara::record::Db::memory().await?).await?;
        c.render("page", context! { post => post(), new, errors })
    };
    let change = |app| turkish(app).routes(|r| _ = r.get("/show", show));
    let site = Site::new(&[("page.html", &template.join("\n====\n"))], context! {}, change).await;
    let html = site.get("/show").await.assert_ok().body;
    let expected = [
        "<b>Merhaba</b> &lt;Ada&gt; Bir,İki, 3 yazı var yok",
        "<span class=\"translation_missing\" title=\"translation missing: tr.page.missing_title\">Missing title</span>",
        "1.234,50 ₺ 1.234.567,891 %45,7 2 yazı a, b ve c",
        "1 Mart 2026 Salı Aralık 3 gün",
        "<div class=\"field_with_errors\"><label for=\"post_title\">Başlık</label></div><label for=\"post_status_draft\">Taslak</label><textarea name=\"post[body]\" id=\"post_body\" placeholder=\"İçerik…\">\n</textarea>",
        "<input type=\"submit\" name=\"commit\" value=\"Yazı Oluştur\"><input type=\"submit\" name=\"commit\" value=\"Yazı Güncelle\">\
         <select name=\"post[status]\" id=\"post_status\"><option value=\"\">Lütfen seçiniz</option><option value=\"a\">a</option></select>",
        "Yazı Başlık <div id=\"error_explanation\"><h2>Yazı kaydedilemedi, 1 hata var:</h2><ul><li>Başlık boş bırakılamaz</li></ul></div> tr",
    ];
    assert_eq!(html.split("\n====\n").collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn cached_fragments() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    let counting = move |app: Application| {
        let count = move || counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        app.helpers(move |env| {
            env.add_function("made", count.clone());
            env.add_filter("shout", |text: String| text.to_uppercase() + "!");
        })
    };
    let files = [
        (
            "page.html",
            "{% call cache(post) %}{{ made() }}{% endcall %} {% call cache('b', post) %}{{ made() }}{% endcall %} \
             {% call cache_if(params.page == '2', 'c') %}{{ made() }}{% endcall %} {% call cache('d', expires_in=0) %}{{ made() }}{% endcall %} \
             {{ render('row', collection=[post], cached=true, x=params.x) }} {{ 'a' | shout }}",
        ),
        ("_row.html", "{{ made() }}{{ x }}"),
    ];
    let edited = || {
        let mut post = post();
        post.updated_at = Some(post.updated_at.unwrap() + 1.seconds());
        post
    };
    let show =
        move |c: Context| async move { c.render("page", context! { post => if c.param("edited").is_some() { edited() } else { post() } }) };
    let remembering = |config: &mut Config| config.cache.store = "memory".into();
    let change = |app| counting(app).configure(remembering).routes(|r| _ = r.get("/show", show));
    let site = Site::new(&files, context! {}, change).await;
    let get = async |query: &str| site.get(&format!("/show?{query}")).await.assert_ok().body;
    assert_eq!(get("page=2").await, "1 2 3 4 5 A!");
    assert_eq!(get("page=2").await, "1 2 3 6 5 A!");
    assert_eq!(get("page=1&x=X").await, "1 2 7 8 9X A!", "other arguments of a partial are another row");
    assert_eq!(get("page=2&edited=1").await, "10 11 3 12 13 A!");
}

#[tokio::test]
async fn pages_that_are_shown_elsewhere() {
    let files = [
        ("show.html", "{{ render('link') }}"),
        ("show.atom", "<content type=\"html\">{{ render('link') | forceescape }}</content>"),
        ("show.xml", "<path>{{ root_path() }}</path>"),
        ("_link.html", "{% call cache('link') %}{{ link_to('Home', '/') }} {{ root_path() }}{% endcall %}"),
    ];
    let show = |c: Context| async move { c.render("show", context! {}) };
    let change = |app: Application| {
        app.configure(|config| config.cache.store = "memory".into()).routes(move |r| {
            r.root(show);
            r.get("/show", show);
        })
    };
    let site = Site::new(&files, context! {}, change).await;
    let get = async |path: &str| site.get(path).await.assert_ok().body;
    let here = "<a href=\"/\">Home</a> /";
    assert_eq!(get("/show").await, here);
    let feed = "<content type=\"html\">&lt;a href=&quot;http://localhost/&quot;&gt;Home&lt;/a&gt; http://localhost/</content>";
    assert_eq!(get("/show.atom").await, feed, "readers of feeds don't know what paths are about");
    assert_eq!((get("/show").await.as_str(), get("/show.xml").await.as_str()), (here, "<path>/</path>"));
}

#[tokio::test]
async fn turbo() {
    let new = Comment { body: "New".into(), ..Default::default() };
    let post = post();
    let site_files = [
        (
            "page.turbo_stream",
            "{{ turbo_stream.append('posts', post) }}\n{{ turbo_stream.replace(post, partial='posts/row', locals={'x': 1}) }}\n\
             {% call turbo_stream.update('count') %}{{ 1 }}<b>{% endcall %}\n{{ turbo_stream.remove(post) }}\n{{ turbo_stream.remove_all('.old') }}\n\
             {{ turbo_stream.prepend('list', '<i>') }}\n{{ turbo_stream.refresh() }}\n{{ turbo_stream.action('morph', 'x', 'y') }}\n\
             {{ turbo_stream.replace(post, method='morph') }}\n{{ turbo_stream.append('rows', partial='posts/row', collection=[post, post], as='item') }}",
        ),
        (
            "page.html",
            "{% call turbo_frame_tag(new) %}x{% endcall %}\n{{ turbo_frame_tag('list', src=post, loading='lazy') }}\n{{ turbo_frame_tag(post, 'edit') }}\n\
             {{ turbo_refreshes_with(method='morph', scroll='preserve') }}\n{{ turbo_exempts_page_from_cache() }}",
        ),
        ("posts/_post.html", "<p>{{ post.id }}</p>"),
        ("posts/_row.html", "<tr>{{ (post or item).id }}{{ x }}</tr>"),
    ];
    let site = Site::new(&site_files, context! { post, new }, |app| app).await;
    let streams = Request::new("GET", "/posts/7").with_header("accept", "text/vnd.turbo-stream.html, text/html");
    let response = site.request(streams).await.assert_ok().assert_header("content-type", "text/vnd.turbo-stream.html; charset=utf-8");
    let stream = |rest: &str| format!("<turbo-stream {rest}</turbo-stream>");
    let expected = [
        stream("action=\"append\" target=\"posts\"><template><p>7</p></template>"),
        stream("action=\"replace\" target=\"post_7\"><template><tr>71</tr></template>"),
        stream("action=\"update\" target=\"count\"><template>1<b></template>"),
        stream("action=\"remove\" target=\"post_7\">"),
        stream("action=\"remove\" targets=\".old\">"),
        stream("action=\"prepend\" target=\"list\"><template>&lt;i&gt;</template>"),
        stream("action=\"refresh\">"),
        stream("action=\"morph\" target=\"x\"><template>y</template>"),
        stream("action=\"replace\" target=\"post_7\" method=\"morph\"><template><p>7</p></template>"),
        stream("action=\"append\" target=\"rows\"><template><tr>7</tr><tr>7</tr></template>"),
    ];
    assert_eq!(response.body.split('\n').collect::<Vec<_>>(), expected);
    let html = site.get("/posts/7").await.assert_ok().body;
    let expected = [
        "<turbo-frame id=\"new_comment\">x</turbo-frame>",
        "<turbo-frame id=\"list\" loading=\"lazy\" src=\"/posts/7\"></turbo-frame>",
        "<turbo-frame id=\"post_7_edit\"></turbo-frame>",
        "<meta name=\"turbo-refresh-method\" content=\"morph\">",
        "<meta name=\"turbo-refresh-scroll\" content=\"preserve\">",
        "<meta name=\"turbo-cache-control\" content=\"no-cache\">",
    ];
    assert_eq!(html.split('\n').collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn languages_and_devices() {
    let files = [
        ("about.html", "plain {{ render('part') }}"),
        ("about.tr.html", "türkçe {{ render('part') }}"),
        ("about+phone.html", "small {{ render('part') }}"),
        ("_part.html", "part"),
        ("_part.tr.html", "parça"),
        ("_part+phone.html", "tiny"),
        ("layouts/application.html", "[{{ content }}]"),
        ("layouts/application+phone.html", "({{ content }})"),
        ("plain.html", "{# {% extends 'x' %} #}{{ render('part') }}"),
        ("own.html", "{#- own layout -#}{% extends 'layouts/own.html' %}{% block main %}{{ render('part') }}{% endblock %}"),
        ("layouts/own.html", "<{% block main %}{% endblock %}>"),
    ];
    let about = |c: Context| async move {
        if let Some(locale) = c.param("locale") {
            c.set_locale(&locale);
        }
        if c.param("phone").is_some() {
            c.set_variant("phone");
        }
        c.render(&c.param("page").unwrap_or_else(|| "about".into()), context! {})
    };
    let site = Site::new(&files, context! {}, |app| app.routes(|r| _ = r.get("/about", about))).await;
    for (query, body) in [
        ("", "[plain part]"),
        ("locale=tr", "[türkçe parça]"),
        ("phone=1", "(small tiny)"),
        ("phone=1&locale=tr", "(türkçe parça)"),
        ("page=plain", "[part]"),
        ("page=own", "<part>"),
    ] {
        assert_eq!(site.get(&format!("/about?{query}")).await.assert_ok().body, body, "{query}");
    }
}

#[tokio::test]
async fn plain_text_goes_by_two_names() {
    let files = [("a.text", "a & {{ '<b>' }}"), ("b.txt", "b"), ("b.tr.text", "be"), ("c.html", "c")];
    let page = |c: Context| async move {
        c.set_locale(&c.param("locale").unwrap_or_else(|| "en".into()));
        c.render(&c.param("page").unwrap_or_default(), context! {})
    };
    let site = Site::new(&files, context! {}, |app| app.routes(move |r| _ = r.get("/:page", page))).await;
    for (path, body) in [("/a.txt", "a & <b>"), ("/a.text", "a & <b>"), ("/b.txt", "b"), ("/b.text", "b"), ("/b.txt?locale=tr", "be")] {
        let answer = site.get(path).await.assert_ok().assert_header("content-type", "text/plain; charset=utf-8");
        assert_eq!(answer.body, body, "{path}");
    }
    let asked = Request::new("GET", "/a").with_header("accept", "text/plain");
    assert_eq!(site.request(asked).await.assert_ok().body, "a & <b>");
    site.get("/c.txt").await.assert_status(406);
}

#[tokio::test]
async fn scripts() {
    let files = [
        (
            "page.html",
            "{{ csrf_meta_tags() }}\n{{ csp_meta_tag() }}\n{{ javascript_importmap_tags() }}\n{{ javascript_tag('x', nonce=true) }}\n\
             {{ stylesheet_link_tag('application') }}{{ asset_path('controllers/hello_controller.js') }}",
        ),
        ("/app/javascript/application.js", "import \"@hotwired/turbo-rails\"\nimport \"controllers\"\n"),
        ("/app/javascript/controllers/index.js", "import { eagerLoadControllersFrom } from '@hotwired/stimulus-loading'"),
        (
            "/app/javascript/controllers/hello_controller.js",
            "import { Controller } from \"@hotwired/stimulus\"\nexport default class extends Controller {}\n",
        ),
        ("/app/assets/stylesheets/application.css", "a { color: red }"),
        ("/config/importmap.toml", "\"chart.js\" = { to = \"https://cdn.com/chart.js\", preload = false }\n"),
    ];
    let secure = |config: &mut Config| {
        config.security.content_security_policy = Some("script-src 'self' 'nonce-{nonce}'".into());
        config.security.csrf_protection = true;
    };
    let site = Site::new(&files, context! {}, |app| app.configure(secure)).await;
    let page = site.get("/posts/7").await.assert_ok();
    let policy = page.header("content-security-policy").unwrap();
    let nonce = policy.split("'nonce-").nth(1).unwrap().trim_end_matches('\'').to_string();
    assert!(nonce.len() >= 16, "{policy}");
    let lines: Vec<&str> = page.body.split('\n').collect();
    assert!(
        lines[0] == "<meta name=\"csrf-param\" content=\"authenticity_token\">"
            && lines[1].starts_with("<meta name=\"csrf-token\" content=\"")
    );
    assert_eq!(lines[2], format!("<meta name=\"csp-nonce\" content=\"{nonce}\">"));
    let map = lines[3].strip_prefix(&format!("<script type=\"importmap\" nonce=\"{nonce}\" data-turbo-track=\"reload\">")).unwrap();
    let map: serde_json::Value = serde_json::from_str(map.strip_suffix("</script>").unwrap()).unwrap();
    let modules: Vec<(&str, &str)> =
        map["imports"].as_object().unwrap().iter().map(|(name, url)| (name.as_str(), url.as_str().unwrap())).collect();
    let names: Vec<&str> = modules.iter().map(|(name, _)| *name).collect();
    let expected = [
        "@hotwired/turbo-rails",
        "@hotwired/turbo",
        "@hotwired/stimulus",
        "@hotwired/stimulus-loading",
        "@rails/actioncable",
        "@rails/activestorage",
        "trix",
        "@rails/actiontext",
        "application",
        "controllers/hello_controller",
        "controllers",
        "chart.js",
    ];
    assert_eq!(names, expected);
    assert!(lines.contains(&format!("<script type=\"module\" nonce=\"{nonce}\">import \"application\"</script>").as_str()));
    assert!(lines.contains(&format!("<script nonce=\"{nonce}\">x</script>").as_str()));

    // Each of them is there, and may be kept for as long as its content is the same. Those that
    // no script of the app imports aren't loaded early.
    let unused = ["chart.js", "@rails/actioncable", "@rails/activestorage", "@rails/actiontext", "trix"];
    for (name, url) in modules {
        let is_preloaded = page.body.contains(&format!("<link rel=\"modulepreload\" href=\"{url}\" nonce=\"{nonce}\">"));
        assert_eq!(is_preloaded, !unused.contains(&name), "{name}");
        if name != "chart.js" {
            let script = site.get(url).await.assert_ok();
            assert!(script.header("content-type").unwrap().starts_with("text/javascript"), "{name}");
            assert!(url.contains("?v=") && script.header("cache-control").unwrap().contains("immutable"), "{url}");
        }
    }
    let turbo = site.get("/assets/turbo.js").await.assert_ok();
    assert!(turbo.body.contains("8.0.23") && !turbo.header("cache-control").unwrap_or_default().contains("immutable"));
}
