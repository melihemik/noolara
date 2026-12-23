use noolara::http::Browsers;
use noolara::prelude::*;

/// What goes for all actions, because `routes.rs` puts them into this one.
pub struct ApplicationController;

impl Controller for ApplicationController {
    async fn before_action(c: &mut Context) -> Result<()> {
        choose_language(c);
        // Those that know WebP images, web push, badges, import maps, nested CSS and `:has`.
        c.allow_browser(Browsers::modern())?;
        if let Some(zone) = c.cookie("time_zone") {
            c.set_time_zone(&zone);
        }
        super::authentication::authenticate(c).await
    }
}

/// `?locale=tr` is remembered. Until somebody chooses one, their browser knows best.
fn choose_language(c: &Context) {
    if let Some(chosen) = c.param("locale").filter(|locale| c.app().i18n().is_available(locale)) {
        c.set_permanent_cookie("locale", chosen.clone());
        c.set_locale(&chosen);
    } else if let Some(locale) = c.cookie("locale").or_else(|| c.preferred_locale()) {
        c.set_locale(&locale);
    }
}
