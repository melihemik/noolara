# Changelog

Before 1.0, a new minor version (0.3, 0.4, ...) may need changes in applications. They are listed
under "Upgrading". Patch versions (0.3.1) don't need any.

## 0.3.0 (December 2026)

Every part of the framework was written again or gone through line by line, and works the same on
SQLite, PostgreSQL and MySQL. What applications have to change is [at the end](#upgrading-from-02).

### Models

- Associations are fields: `comments: HasMany<Comment>`, `post: BelongsTo<Post>`,
  `profile: HasOne<Profile>`. They can be polymorphic, go through other models or a join table, count
  and touch their owners, be saved with it from nested forms, and be loaded with
  `includes("comments.author")`.
- **New:** a parent can be of several models: `#[derive(Polymorphic)] enum Commentable { Post(Post),
  Photo(Photo) }` for `commentable: BelongsTo<Commentable>`. It can also be destroyed with the record
  and have its fields in the same form, which makes it what Rails calls a delegated type.
- Keys are numbers, UUIDs or texts. Columns are exact decimals, times, dates, JSON, UUIDs, addresses,
  time zones, enums of their own, ranges (`nights: Range<NaiveDate>`), or lists of all of them.
- **New:** keys of several columns: `#[model(primary_key = "store_id, sku")] id: Id<(i64, String)>`.
  `Product::find(db, (3, "T-1"))` finds the record, `/products/3_T-1` is its address, and
  associations, forms, files and fixtures know such keys, too. Each table of an application for many
  customers can have the customer in its key, next to a number of the database.
- Dirty tracking, optimistic locking (`lock_version`) and pessimistic (`with_lock`), single table
  inheritance, `#[normalizes(..)]`, `#[secure_token]`, virtual attributes, conditional validations.
- Callbacks are asynchronous and get the database. Those after the commit run once for each record.
- `#[encrypts]` keeps a column encrypted; `#[encrypts(deterministic)]` still finds records by it.
- `signed_id` and `find_signed` for links that expire, and global ids (`gid://blog/User/1`).
- What a form sends and doesn't fit a field is reported with the other validation errors.
- `Post::no_touching(..)` and `record::no_touching(..)` leave timestamps alone while something runs, and
  `Notification::suppress(..)` doesn't save the records that others make in their callbacks.

### Queries and databases

- Several columns can be compared together: `where_in("title, year", [("Dune", 1984), ("Dune", 2021)])`.
- `where_has_any("tags", ["rust", "web"])` and `where_has_all` look into lists.
- Conditions are values instead of texts: `or`, `not`, `merge`, subqueries, common table expressions,
  `where_missing`, batches, grouped calculations, bulk inserts and upserts, locks. Pages of records
  that are equal in their order never repeat or skip one.
- The databases' own drivers are used, so that sums, decimals and times are exact everywhere.
- **New:** all types of PostgreSQL can be read and written: enumerations, arrays, ranges, addresses,
  composite types, and those of extensions such as `citext`, `hstore` and `vector`. A value becomes what
  its column needs, so `where_eq("address", "10.0.0.7")` needs no cast.
- Transactions within transactions, `after_commit`, `after_rollback`, and `Db::rehearse` for work that
  is never kept. All handles belong to a transaction that is open, not only the one it gives.
- Several databases (`[databases.animals]`) with migrations of their own, and copies that answer
  the questions of requests that change nothing (`replicas`).
- `query_tags = ["controller", "action", "job"]` lets every statement say where it comes from, for the
  lists of slow ones that databases have. `optimizer_hints` tells them how to find rows.
- Errors say what is wrong: a row that isn't unique or that another one excludes, a missing parent, a
  deadlock, a lock that somebody else has, a server that can't be reached, and which statement it was.
- A statement that the database gives up because of a deadlock is done again, unless it's part of a
  transaction.

### Migrations

- Columns, defaults, types, references, foreign keys, checks and join tables can be added, changed,
  renamed and removed, with the way back worked out. SQLite tables are built anew where they have to
  be, without losing rows, and a migration that fails leaves nothing behind (except on MySQL, which
  can't undo changes to tables).
- Indexes on expressions, with an order, conditions, other columns in them, and the special kinds of
  PostgreSQL and MySQL. `remove_index` finds them by their columns.
- **New:** `src/db/schema.rs` (`db/schema.rb`) shows how the tables look after all migrations.
  `db:migrate` writes it, and new databases are made from it, those of tests too. Old migrations can
  be deleted. It describes all that migrations can make, and views, functions, triggers and more.
- Comments, collations, computed columns that aren't stored, keys and foreign keys of several columns.
- **New:** `create_enum`, `enable_extension`, arrays (`t.string("tags").array()`) and all other types of
  PostgreSQL (`t.column("address", "inet")`), unique and exclusion constraints, constraints that are
  checked when the transaction ends (`deferrable`), and those that are added without looking at the
  rows of a large table (`validate(false)`). SQLite and MySQL get what comes closest.
- New commands: `db:migrate:up`, `:down`, `:redo` and `:reset`, `db:forward`, `db:schema:dump` and
  `:load`, `db:version`, `db:abort_if_pending_migrations`. Migrations tell what they do and how long it
  takes.

### Requests

- One way through the application for the network and for tests: hosts, HTTPS, CORS, files,
  middleware, the action, sessions, conditional requests, error pages.
- Resources are drawn as they read: `r.resources::<PostsController>("posts").only(&["index", "show"])`,
  with `path`, `param`, `shallow`, nested ones, constraints, defaults and optional segments.
- Signed and encrypted cookies that expire, sessions in cookies, in the cache or in the database, and
  rate limits that several servers share.
- `params.slice(&["q", "order"])` and `params.except(&["page"])`.
- JSON may leave out what it's about: `{"title": "Hi"}` for the `PostsController` means the same as
  `{"post": {"title": "Hi"}}`.
- `fresh_when`, ranges, streams, server-sent events, files that are compressed beforehand, content
  security policies with nonces, `allow_browser`, trusted proxies.
- An error page for development with the lines around the mistake, and hints for misspelled settings.
- Fixed: open redirects, cookies that could be swapped or outlive their time, requests forged for
  controllers without a base controller, addresses and hosts made up by clients, passwords in the
  log, names of files outside of ASCII. A panic in an action no longer closes the connection.

### Views

- Templates know their records: `link_to(post.title, post)`, `render(posts)`, `form_with(model=post)`.
- Forms with all kinds of fields and nested records keep what visitors have typed, even if it
  doesn't fit.
- `f.date_select("born_on")`, `time_select` and `datetime_select` let visitors choose dates and times
  piece by piece, in the order of their language.
- Partials with collections, spacers, layouts and a cache, `content_for`, cached fragments,
  templates for languages and devices (`about.tr+phone.html`), helpers of the application.
- Numbers, dates and lists in the language of the page; `sanitize` for HTML from visitors.
- Turbo, Stimulus and import maps come with the framework: no build step, no CDN. `r.pwa()` makes a
  site an app that can be installed.
- Asking for an association that isn't loaded is an error in development and tests, which says
  what to add to the query, instead of looking as if there were nothing.
- In development templates, styles and now translations show changes at once.
- Fixed: pages stayed in memory after they were rendered.

### Engines

- **New:** a part of an application can come from another crate: `r.mount("/shop", shop::engine())`.
  An engine brings its routes, controllers, models, migrations, templates, styles, scripts,
  translations, jobs and seeds along. Its links, partials and texts are its own without saying so,
  and `main_app.root_path()` leads out of it.
- The application has the last word: a template, style or translation of the same name takes the
  place of that of the engine.
- `#[model(namespace = "shop")]` puts a model and its table (`shop_products`) into a part of the
  application, with or without an engine.
- `noolara::files!()` puts the files of an engine into programs that are built for production.
- `noolara new shop --engine` makes an engine with a small application around it, for trying it and
  for its tests. In the directory of an application, `noolara new engines/shop --engine` adds it to
  that one as well. `generate` writes code for the engine there.

### Jobs

- Priorities, queues, limits for jobs of a kind, recurring jobs (`every monday at 9:30`), jobs that go
  on where they were interrupted, and enqueuing many with few statements.
- Jobs that are enqueued in a transaction belong to it. They run in the language and time zone of
  the request.
- Callbacks: `before_enqueue`, `after_enqueue` and `after_discard`. `Application::around_jobs`
  surrounds all jobs, and `Application::pass_to_jobs` lets them know what the request knew, such as
  the current account.
- Panics and unreadable jobs no longer stop the worker, long jobs aren't done twice, and
  `jobs:failed`, `jobs:retry`, `jobs:discard` and `jobs:clear` look after what has failed. A job whose
  error says `Retry::Discard` isn't a failure for tests and `inline` jobs either.

### Mails

- `deliver_now`, `deliver_later`, `deliver_in` and `deliver_at` are methods of the mail; subjects come
  from the translations, links are complete addresses, pictures can be shown inline.
- Previews at `/noolara/mailers`, interceptors, observers, delivery methods of your own.
- Mails that fail are tried again, unless they are refused for good.
- **New:** mailboxes (Action Mailbox) for mails that people send to the application, from a mail
  server on the same machine or from Postmark, SendGrid, Mailgun and Mandrill, with pages at
  `/noolara/mailbox` to try them.

### Live updates

- Channels are values with a state of their own; connections know who is at the other end, can
  refuse visitors and be closed later.
- `record.broadcast_to(..)` and `TurboStream::broadcast_to(..)` wait for the commit and, with
  `adapter = "database"`, reach the pages of all processes. `@rails/actioncable` comes with the
  framework.
- The server ends in order: running requests and jobs are finished, pages connect to the next one.

### Files and texts

- Files are fields (`avatar: HasOneAttached`, `documents: HasManyAttached`) that are validated, saved
  and destroyed with the record. Services: disk, memory, mirrors, your own, and Amazon S3 and all
  that works the same way (feature `s3`).
- Direct uploads, addresses that expire, ranges, and versions of images (feature `images`).
- **New:** pages show PDFs and videos as images (`document.representation(..)`), if Poppler or MuPDF
  and FFmpeg are installed, and know how long videos and sounds are. `Application::previewer` and
  `Application::analyzer` do the same for other files, and `storage().local_file(&blob)` hands files
  to other programs.
- What a file is comes from its content, and nothing that could run scripts is shown by the site.
- **New:** `body: HasRichText` (Action Text) is a text with formatting, pictures, files and records in
  it, with the editor Trix, and is harmless whatever is in the database.

### Cache, time and languages

- The cache is asynchronous and can be in memory, files, the database or a store of your own. It
  can hand out what is stale while somebody makes it anew.
- `time_zone` for the application and for each request: in templates, forms, parameters, queries and
  jobs, and `today()` is the day of the reader.
- Translated names, messages, numbers, dates and distances in time.

### Watching

- Events of requests, templates, statements, jobs, mails and more (`Application::subscribe`), and
  `Application::on_error` for what goes wrong. `Server-Timing` shows browsers how long the parts of
  a request took.

### Tests

- **New:** system tests. `client.browser()` opens the application in Chrome for a visitor who clicks,
  types, chooses, drags, answers dialogs and reads, and waits for whatever takes a while. Failures
  leave a picture of the page. No driver is needed.
- `assert_select` finds the elements of a page or mail with CSS selectors.
- Fixtures, a database for each test that runs at the same time, clocks that can be set
  (`client.travel(3.days())`), several visitors, WebSockets, uploads, incoming mails, events.
- On a server, the databases for tests are made again when a migration or the schema has changed.

### Commands and generators

- `noolara new` writes complete applications for SQLite, PostgreSQL or MySQL, with or without pages,
  with tests, a workflow for GitHub and a Dockerfile.
- New generators: `scaffold_controller`, `rich_text`, `mailbox`, `stimulus`, `task`,
  `integration_test` and `system_test`. They add actions to controllers that exist, `destroy` takes
  back what one has written, and templates in `lib/templates` replace those of the framework.
- References can have names of their own, `author:references{user}`, or lead to one of several models,
  `commentable:references{post.photo}`. All models that are involved get their associations.
- `noolara` works in all directories of an application and runs its commands, also those that it adds
  with `Application::task`. `help COMMAND` explains them; what is mistyped is an error.
- **New:** `noolara dev` starts the server, and builds and starts it again whenever the code or the
  settings change. Requests wait for the new program meanwhile. What the compiler doesn't like is
  shown in the browser, and the page is there again as soon as it's right.
- New: `dbconsole`, `stats`, `notes`, `routes -c`, `time:zones`, `tmp:clear`, `credentials:fetch`.
- Commands that destroy data refuse to do so in production.
- Settings can come from the encrypted credentials and from variables
  (`NOOLARA__MAILER__SMTP__PASSWORD`).

### Production

- **New:** `cargo build --release` makes one file that is all a server needs. With
  `noolara::run!(blog::application)` in `src/main.rs`, a program contains its templates, styles, scripts,
  translations and settings, and what is in `public`. Files next to it take the place of those in it.
  Keys are never in there. `noolara::run(blog::application)` works as before.
- Images for Docker consist of this one file.

### Upgrading from 0.2

These steps were tried with the example application of 0.2 and its databases. It needed changes in 13
places, all of which the compiler has found; its templates and tests are the same as before.

**Cargo.toml.** Rust 1.89 or later is needed. Say which version the application is written for, so
that `cargo update` doesn't take a later one that needs changes:

```toml
noolara = { git = "https://github.com/melihemik/noolara", version = "0.3" }
```

**Models.** Associations are fields now. The methods with the same names, such as `post.comments()` for
a query and `comment.post(db)` for the record, come with them:

```rust
pub struct Post {
    pub id: Option<i64>, // or `Id`, which also goes for other kinds of keys
    #[has_many(dependent = "delete_all")]
    pub comments: HasMany<Comment>, // instead of `fn comments` and `destroy_dependents`
}

pub struct Comment {
    pub id: Option<i64>,
    pub post_id: Option<i64>,
    #[belongs_to(optional)] // without this, a comment needs a post
    pub post: BelongsTo<Post>, // instead of `fn post`
}
```

**Other code.**

| Before | Now |
|---|---|
| `fn before_save(&mut self)` and other hooks | `async fn before_save(&mut self, db: &Db)` |
| `app.db()` returns an `Option` | a `Result`; the option is `app.database()` |
| `r.resource_with::<C>("session", ResourceOptions::default().only(&["new"]), \|_\| {})` | `r.resource::<C>("session").only(&["new"])` |
| `c.rate_limit(10, 3.minutes())` | `c.rate_limit(10, 3.minutes()).await` |
| `app.cache().read("key")`, `write`, `increment`, ... | the same with `.await` |
| `app.mailer().compose(app, "mailer/hello", data)` | `app.mailer().compose("mailer/hello", data)` |
| `app.mailer().deliver_later(app, mail).await?` | `mail.deliver_later().await?` |
| `async fn subscribed(sub: &mut Subscription)` in a channel | `async fn subscribed(&mut self, sub: &Subscription)`, and `#[derive(Default)]` for the channel |
| `async fn receive(sub, data)` | `async fn perform(&mut self, sub: &Subscription, action: &str, params: Params)` |
| `cable().broadcast("chat", &data);` | `cable().broadcast("chat", &data).await?;` |
| `storage().attach_to(db, &user, "avatar", &blob)` | the field `avatar: HasOneAttached` |

**The database.** `db:migrate` changes the framework's tables; files, links to them and jobs that wait
are kept. On PostgreSQL, 0.2 stored dates and times as texts, so the tables of the application need a
migration:

```rust
fn up(&self, s: &mut Schema) {
    for table in ["posts", "comments", "users"] {
        s.change_column(table, "created_at", ColumnType::DateTime);
        s.change_column(table, "updated_at", ColumnType::DateTime);
    }
}
```

For the file with the schema run `cargo run -- db:schema:dump`, which also says how to register it. An
application works without one as before.

**One file for production.** Write `noolara::run!(blog::application)` in `src/main.rs`, and copy
[`build.rs`](examples/blog/build.rs) next to `Cargo.toml`. Then the `Dockerfile` has to copy nothing but
the program. If `CONFIG_PATH` names a file that isn't there, that's an error now.

**Visitors** have to sign in again, because cookies are encrypted in another way.

**Scripts.** Turbo, Stimulus and Action Cable come with the framework, so those of a CDN can go. The
layout of a new application (`noolara new`) shows how.

## 0.2.0 (December 2026)

The first version as a framework: models, migrations, routes, controllers, templates, jobs, mails,
channels, files, translations, a cache, generators and a command line.
