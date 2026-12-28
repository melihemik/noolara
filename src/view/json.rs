//! Whether a template is writing JSON. Texts and keys look different there.

use std::cell::Cell;

thread_local! {
    static IS_JSON: Cell<bool> = const { Cell::new(false) };
}

struct Restore(bool);

impl Drop for Restore {
    fn drop(&mut self) {
        IS_JSON.set(self.0);
    }
}

pub(crate) fn is_json() -> bool {
    IS_JSON.get()
}

/// Write values as JSON, the way that the answers of an API have them.
pub(crate) fn as_json<T>(write: impl FnOnce() -> T) -> T {
    let _before = Restore(IS_JSON.replace(true));
    write()
}

/// Write a page, even if it will be a part of some JSON.
pub(crate) fn as_page<T>(write: impl FnOnce() -> T) -> T {
    let _before = Restore(IS_JSON.replace(false));
    write()
}
