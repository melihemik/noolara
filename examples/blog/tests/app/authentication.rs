use crate::support::{signed_in, visitor};
use blog::models::{Session, User};
use noolara::prelude::*;

#[tokio::test]
async fn sign_in_and_out() {
    let client = visitor().await;
    client.get("/session/new").await.assert_ok();
    let form = [("email_address", "Ada@example.com "), ("password", "password")];
    client.post_form("/session", &form).await.assert_redirected_to("/");
    assert_eq!(Session::count(client.db()).await.unwrap(), 1);

    client.delete("/session").await.assert_redirected_to("/session/new");
    assert_eq!(Session::count(client.db()).await.unwrap(), 0);
}

#[tokio::test]
async fn wrong_password() {
    let client = visitor().await;
    let form = [("email_address", "ada@example.com"), ("password", "passwort")];
    client.post_form("/session", &form).await.assert_redirected_to("/session/new");
    client.get("/session/new").await.assert_contains("Try another email address or password.");
}

#[tokio::test]
async fn sign_up() {
    let client = visitor().await;
    client.get("/registration/new").await.assert_ok();
    let form = |confirmation| {
        [
            ("user[name]", "Annie"),
            ("user[email_address]", "new@example.com"),
            ("user[password]", "a new password"),
            ("user[password_confirmation]", confirmation),
        ]
    };
    client.post_form("/registration", &form("another one")).await.assert_status(422);
    client.post_form("/registration", &form("a new password")).await.assert_redirected_to("/");
    client.get("/").await.assert_contains("Welcome, Annie!");
    assert_eq!(Session::count(client.db()).await.unwrap(), 1);
}

#[tokio::test]
async fn new_password() {
    let client = signed_in("ada").await;
    client.get("/passwords/new").await.assert_ok();
    client.post_form("/passwords", &[("email_address", "nobody@example.com")]).await.assert_redirect();
    assert_eq!(client.app().mailer().deliveries().len(), 0);
    client.post_form("/passwords", &[("email_address", "ada@example.com")]).await.assert_redirect();
    client.app().jobs().perform_enqueued().await.unwrap();
    assert_eq!(client.app().mailer().deliveries().len(), 1);

    let user: User = client.fixture("ada").await;
    let token = user.password_reset_token().unwrap();
    client.get(&format!("/passwords/{token}/edit")).await.assert_ok();
    let form = |confirmation| [("user[password]", "a new password"), ("user[password_confirmation]", confirmation)];
    let path = format!("/passwords/{token}");
    client.patch_form(&path, &form("another one")).await.assert_status(422);
    client.patch_form(&path, &form("a new password")).await.assert_redirected_to("/session/new");

    // The old password and the link are of no use anymore, and all devices are signed out.
    assert_eq!(Session::count(client.db()).await.unwrap(), 0);
    client.get(&format!("{path}/edit")).await.assert_redirected_to("/passwords/new");
    let user: User = client.fixture("ada").await;
    assert!(user.authenticate("a new password") && !user.authenticate("password"));
}

#[tokio::test]
async fn languages() {
    let client = visitor().await;
    client.get("/session/new").await.assert_contains("<html lang=\"en\">").assert_contains("Sign in");
    // Once chosen, it stays.
    client.get("/?locale=tr").await.assert_contains("Giriş yap");
    client.get("/session/new").await.assert_contains("<html lang=\"tr\">").assert_contains("E-posta adresi");
    client.get("/?locale=xx").await.assert_contains("Giriş yap");
}
