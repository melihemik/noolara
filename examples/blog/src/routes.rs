use crate::controllers;
#[allow(unused_imports)]
use noolara::prelude::*;

/// `config/routes.rb` — see `cargo run -- routes`.
pub fn draw(r: &mut Router) {
    r.root(controllers::pages_controller::home).name("root");

    r.resources::<controllers::posts_controller::PostsController>("posts");
    r.resources::<controllers::comments_controller::CommentsController>("comments");
    r.resource_with::<controllers::sessions_controller::SessionsController>(
        "session",
        ResourceOptions::default().only(&["new", "create", "destroy"]),
        |_| {},
    );
    r.resource_with::<controllers::registrations_controller::RegistrationsController>(
        "registration",
        ResourceOptions::default().only(&["new", "create"]),
        |_| {},
    );
    // noolara:routes

    // Reveal health status on /up: 200 when the app boots, 500 otherwise.
    r.health_check("/up");
}
