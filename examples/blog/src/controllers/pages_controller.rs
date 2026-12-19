use noolara::prelude::*;

pub async fn home(c: Context) -> noolara::Result<Response> {
    c.render("pages/home", context! { version => env!("CARGO_PKG_VERSION") })
}
