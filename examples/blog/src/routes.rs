use crate::controllers::*;
use noolara::prelude::*;

/// Which address leads to which action. `cargo run -- routes` lists them.
pub fn draw(r: &mut Router) {
    // For load balancers and monitoring: 200 if the app works.
    r.health_check("/up");

    // Makes the site an app that can be installed, with the files in app/views/pwa.
    r.pwa();

    r.controller::<ApplicationController>(|r| {
        r.controller::<PostsController>(|r| {
            r.root(PostsController::index);
        });
        r.resources::<PostsController>("posts").nested(|r| {
            r.resources::<CommentsController>("comments").only(&["create", "destroy"]);
        });
        r.resource::<SessionsController>("session").only(&["new", "create", "destroy"]);
        r.resource::<RegistrationsController>("registration").only(&["new", "create"]);
        r.resources::<PasswordsController>("passwords").param("token").only(&["new", "create", "edit", "update"]);
        // noolara:routes
    });
}
