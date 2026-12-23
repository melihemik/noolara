//! The records in the database. `cargo run -- generate model` adds more.

mod comment;
mod post;
mod session;
mod tag;
mod user;

pub use comment::Comment;
pub use post::Post;
pub use session::Session;
pub use tag::Tag;
pub use user::User;
