//! `generate authentication`: users who sign up, sign in and choose a new password.

use super::Run;
use super::field::{Key, parse_all};
use super::migration::create_table;
use crate::error::{Error, Result};
use minijinja::context;

pub(super) fn authentication(run: &Run) -> Result<()> {
    if let Some(engine) = run.engine() {
        return Err(Error::msg(format!(
            "{engine} is an engine, and people sign in to the application that it's in. The documentation of `noolara::app::engine` says \
             how it gets to know them"
        )));
    }
    let has_uuids = run.option("primary-key-type") == "uuid";
    let values = context! {
        library => run.library(),
        id => if has_uuids { "Id<Uuid>" } else { "Id" },
        key => if has_uuids { "Uuid" } else { "i64" },
    };
    let fields = |specs: &[&str]| parse_all(&specs.iter().map(|spec| spec.to_string()).collect::<Vec<_>>());
    create_table(run, "users", &fields(&["email_address:email!:uniq", "password:digest"])?)?;
    let mut columns = fields(&["user:references", "ip_address", "user_agent:text"])?;
    let key = if has_uuids { Key::Uuid } else { Key::Number };
    columns.iter_mut().for_each(|column| column.key = key);
    create_table(run, "sessions", &columns)?;
    for model in ["session", "user"] {
        run.create(&format!("src/models/{model}.rs"), &format!("authentication/{model}.rs"), values.clone())?;
        let class = crate::support::camelize(model);
        run.files.declare("src/models/mod.rs", &[&format!("mod {model};"), &format!("pub use {model}::{class};")])?;
    }

    let file = |path: &str, template: &str| run.create(path, &format!("authentication/{template}"), values.clone());
    file("src/controllers/authentication.rs", "authentication.rs")?;
    run.files.declare("src/controllers/mod.rs", &["pub mod authentication;"])?;
    let controller = "src/controllers/application_controller.rs";
    let (from, to) = if run.files.read(controller).contains("allow_browser") {
        BEHIND_THE_BROWSER
    } else {
        ("impl Controller for ApplicationController {}", ALONE)
    };
    run.files.replace(controller, from, to)?;
    for (name, class) in
        [("passwords", "PasswordsController"), ("registrations", "RegistrationsController"), ("sessions", "SessionsController")]
    {
        file(&format!("src/controllers/{name}_controller.rs"), &format!("{name}_controller.rs"))?;
        let declaration = [format!("mod {name}_controller;"), format!("pub use {name}_controller::{class};")];
        run.files.declare("src/controllers/mod.rs", &[&declaration[0], &declaration[1]])?;
    }
    for (view, template) in [
        ("passwords/edit.html", "passwords_edit.html"),
        ("passwords/new.html", "passwords_new.html"),
        ("registrations/new.html", "registrations_new.html"),
        ("sessions/new.html", "sessions_new.html"),
        ("passwords_mailer/reset.html", "reset.html"),
        ("passwords_mailer/reset.text", "reset.text"),
    ] {
        file(&format!("app/views/{view}"), template)?;
    }
    for route in [
        "r.resource::<SessionsController>(\"session\").only(&[\"new\", \"create\", \"destroy\"]);",
        "r.resource::<RegistrationsController>(\"registration\").only(&[\"new\", \"create\"]);",
        "r.resources::<PasswordsController>(\"passwords\").param(\"token\").only(&[\"new\", \"create\", \"edit\", \"update\"]);",
    ] {
        run.files.insert("src/routes.rs", "// noolara:routes", route)?;
    }

    file("src/mailers/passwords_mailer.rs", "passwords_mailer.rs")?;
    run.files.declare("src/mailers/mod.rs", &["mod passwords_mailer;", "pub use passwords_mailer::PasswordsMailer;"])?;
    let preview = ".mail_preview(\"passwords_mailer/reset\", |app| async move { PasswordsMailer::reset(&crate::models::User::query().first_or_err(app.db()?).await?) })";
    run.files.insert("src/mailers/mod.rs", "// noolara:mailers", preview)?;

    file("src/channels/connection.rs", "connection.rs")?;
    run.files.declare("src/channels/mod.rs", &["mod connection;", "pub use connection::Connection;"])?;
    run.files.insert("src/channels/mod.rs", "// noolara:channels", ".cable_connection::<Connection>()")?;

    if run.has("test") {
        file("tests/fixtures/users.yml", "users.yml")?;
        run.test("authentication", "authentication/test.rs", values.clone())?;
        let library = run.library();
        run.files.replace("tests/app/support.rs", &visitor(&library, "client"), &(visitor(&library, "visitor") + CLIENT))?;
    }
    run.hint(HINT);
    Ok(())
}

/// The function of new applications that makes a client for tests.
fn visitor(library: &str, name: &str) -> String {
    format!(
        "pub async fn {name}() -> TestClient {{
    let config = Config::test(env!(\"CARGO_MANIFEST_DIR\")).unwrap();
    TestClient::build({library}::application(config)).await.unwrap()
}}
"
    )
}

/// How the filter for all actions changes if there is one that looks at the browser.
const BEHIND_THE_BROWSER: (&str, &str) = (
    "        c.allow_browser(Browsers::modern())
    }",
    "        c.allow_browser(Browsers::modern())?;
        super::authentication::authenticate(c).await
    }",
);

const ALONE: &str = "\
impl Controller for ApplicationController {
    async fn before_action(c: &mut Context) -> Result<()> {
        super::authentication::authenticate(c).await
    }
}
";

const CLIENT: &str = "
/// The same for someone who is signed in: the user `one`.
pub async fn client() -> TestClient {
    let client = visitor().await;
    let form = [(\"email_address\", \"one@example.com\"), (\"password\", \"password\")];
    client.post_form(\"/session\", &form).await.assert_redirect();
    client
}
";

const HINT: &str = "\
All pages need someone who is signed in now, except for those in PUBLIC in
src/controllers/authentication.rs. Actions get them with `current_user(&c)?`, and templates have
them as `current_user`. For the layout, for example:

  {% if current_user %}
    {{ button_to(\"Sign out\", session_path(), method=\"delete\") }}
  {% else %}
    {{ link_to(\"Sign in\", new_session_path()) }}
  {% endif %}

Create the tables with `cargo run -- db:migrate`.";
