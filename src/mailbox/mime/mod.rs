//! Reading mails the way they travel: RFC 5322 for the headers, MIME for the rest.
//!
//! Anybody can send anything to an app that takes mails. So nothing in here fails, takes more time
//! than the length of a mail explains, or goes deeper than the stack allows.

mod address;
mod headers;
mod parts;
mod words;

pub use address::Address;
pub(super) use address::read_addresses;
pub(super) use headers::{Headers, read_date, read_ids};
pub(super) use parts::{Part, read};
pub(super) use words::from_hex_after;
