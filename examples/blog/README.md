# Blog

The example application of [noolara](../..): several people write, others read and comment.

```sh
cd examples/blog
cargo run -- db:prepare     # the database, with two authors and some posts
cargo run -- dev            # http://localhost:3000, started again when the code changes
cargo test                  # requests, jobs, mails
cargo test --test system    # people with a browser; SHOW_BROWSER=1 shows it
```

Sign in as `ada@example.com` or `grace@example.com`, with the password `password`. In two browsers
it's more fun: comments appear in both, and each shows how many are reading.

## What to look at

It began with `noolara new blog` and the generators, and has this in it:

| | |
|---|---|
| Models with associations, validations, callbacks and scopes | `src/models/post.rs`, `comment.rs` |
| Tags as text in a form, and as records in the database | `src/models/tag.rs`, `after_save` of `Post` |
| Pictures in several sizes, checked before they are kept | `cover` of `Post` |
| Texts with formatting and pictures, and an editor for them | `body` of `Post`, `app/views/rich_text`, `app/assets/stylesheets/rich_text.css` |
| Signing in and up, forgotten passwords, attempts that are limited | `src/controllers/authentication.rs` and what is next to it |
| Who may do what: drafts, posts and comments of others | `Post::visible_to`, `own_post`, `Comment::is_deletable_by` |
| One action, several formats: HTML, JSON, Atom, Turbo Streams | `src/controllers/posts_controller.rs`, `comments_controller.rs` |
| Pages that change while people look at them | `after_create_commit` of `Comment`, `src/jobs/announce_post_job.rs` |
| A channel with a script for it | `src/channels/readers_channel.rs`, `app/javascript/controllers/readers_controller.js` |
| Work that is due later, and work that is due every day | `src/jobs` |
| Mails, and what they look like at `/noolara/mailers` | `src/mailers`, `app/views/comments_mailer` |
| Answers to these mails, which become comments. `/noolara/mailbox` has a form for trying it | `src/mailboxes` |
| Two languages, chosen by the browser or the visitor | `config/locales`, `src/controllers/application_controller.rs` |
| Parts of pages that are cached | `app/views/posts/_post.html` |
| A command: `cargo run -- posts:import ada@example.com notes/*.txt` | `src/tasks/posts.rs` |
| Tests with fixtures for all of it, and system tests in Chrome | `tests/app`, `tests/system` |

It runs on PostgreSQL and MySQL too: add the feature `postgres` or `mysql` to noolara in
`Cargo.toml`, and set `DATABASE_URL`.
