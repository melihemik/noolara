//! Mails that the application gets. `cargo run -- generate mailbox` adds more mailboxes.
//!
//! In production they come from a mail server, or from a service that sends them to a URL of the
//! application. For the service, config/environments/production.toml needs
//!
//! ```toml
//! [mailbox]
//! ingress = "postmark"
//! ```
//!
//! and its secret belongs into the credentials, or into NOOLARA__MAILBOX__SECRET. The documentation
//! of `noolara::mailbox` lists all services, and says what they want to know.

mod replies_mailbox;

pub use replies_mailbox::RepliesMailbox;

use noolara::prelude::*;

/// Which mailbox gets which mails. The first one that is right for a mail gets it.
pub fn register(app: Application) -> Application {
    app.mailbox::<RepliesMailbox>("replies+:token")
    // noolara:mailboxes
}
