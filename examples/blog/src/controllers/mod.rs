//! What the application does with requests. `cargo run -- generate controller` adds more.

mod application_controller;
pub mod authentication;
mod comments_controller;
mod passwords_controller;
mod posts_controller;
mod registrations_controller;
mod sessions_controller;

pub use application_controller::ApplicationController;
pub use comments_controller::CommentsController;
pub use passwords_controller::PasswordsController;
pub use posts_controller::PostsController;
pub use registrations_controller::RegistrationsController;
pub use sessions_controller::SessionsController;
