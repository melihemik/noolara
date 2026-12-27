use crate::support::visitor;

#[tokio::test]
async fn signing_up() {
    let page = visitor().await.browser().await;
    page.visit("/").await;
    page.click_on("Sign in").await;
    page.click_on("Sign up").await;
    page.fill_in("Name", "Hedy").await;
    page.fill_in("Email address", "hedy@example.com").await;
    for (confirmation, message) in [("frequent", "Password confirmation doesn't match"), ("frequency", "Welcome, Hedy!")] {
        page.fill_in("Password", "frequency").await;
        page.fill_in("Password confirmation", confirmation).await;
        page.click_on("Sign up").await;
        page.assert_text(message).await;
    }
    page.click_on("Sign out").await;
    page.assert_text("You are signed out.").await;
}

#[tokio::test]
async fn another_language() {
    let page = visitor().await.browser().await;
    page.visit("/").await;
    page.click_on("Türkçe").await;
    page.assert_selector("html[lang=tr]").await;
    page.within("header").assert_text("Giriş yap").await;
    // Scripts know it, too, and what time it is where people are.
    let compiler = page.within("#posts article").with_text("compiler");
    compiler.assert_text("3 Şubat 2026 07:05").await;
    page.set_time_zone("America/New_York").await;
    page.reload().await;
    compiler.assert_text("2 Şubat 2026 23:05").await;
}

#[tokio::test]
async fn a_small_screen() {
    let page = visitor().await.browser().await;
    page.resize(390, 844).await;
    page.visit("/").await;
    let surplus: i32 = page.evaluate("document.documentElement.scrollWidth - innerWidth").await;
    assert!(surplus <= 0, "the page is {surplus} pixels too wide");
}
