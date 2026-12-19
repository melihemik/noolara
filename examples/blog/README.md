# Blog

A [noolara](https://github.com/melihemik/noolara) application.

```sh
cargo run -- db:prepare   # create the database and run migrations
cargo run                 # start the server on http://localhost:3000
cargo run -- routes       # list routes
cargo run -- g scaffold Post title:string body:text
cargo test
```
