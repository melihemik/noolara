use crate::support::{signed_in, visitor};

/// From the empty form to the home page of others, who don't have to do anything for it.
#[tokio::test]
async fn writing() {
    let client = signed_in("ada").await;
    let (ada, reader) = (client.browser().await, client.new_session().browser().await);
    reader.visit("/").await;
    reader.assert_count("#posts article", 2).await;

    ada.visit("/").await;
    ada.click_on("Write").await;
    ada.click_on("Save").await;
    ada.assert_text("Title can't be blank").await;
    ada.assert_text("Text can't be blank").await;

    ada.fill_in("Title", "Fresh from the press").await;
    ada.fill_in_rich_text("Text", "<h1>Hello</h1><div>This is <strong>new</strong>.</div>").await;
    ada.fill_in("Tags", "news, history").await;
    ada.attach_file("Picture", "app/assets/images/cover-1.webp").await;
    ada.fill_in("Published at", "2026-01-02T03:04").await;
    ada.click_on("Save").await;
    ada.assert_text("Your post is saved.").await;
    ada.within("article strong").assert_text("new").await;

    client.app().jobs().perform_enqueued().await.unwrap();
    let first = reader.within("#posts article:first-child");
    first.assert_text("Fresh from the press").await;
    first.assert_text("#history #news").await;
    let width: u32 = reader
        .evaluate("document.querySelector('#posts img').decode().then(() => document.querySelector('#posts img').naturalWidth)")
        .await;
    assert!(width >= 160, "the picture is {width} pixels wide");
}

#[tokio::test]
async fn deleting_asks_first() {
    let page = signed_in("ada").await.browser().await;
    page.visit("/").await;
    page.click_on("Not finished yet").await;
    let question = page.dismiss_confirm(page.click_on("Delete")).await;
    assert_eq!(question, "Do you really want to delete this post?");
    page.within("h1").assert_text("Not finished yet").await;
    page.accept_confirm(page.click_on("Delete")).await;
    page.assert_text("Your post is deleted.").await;
    page.assert_no_text("Not finished yet").await;
}

#[tokio::test]
async fn searching() {
    let page = visitor().await.browser().await;
    page.visit("/").await;
    page.fill_in("Search", "ALGEBRA").await;
    page.press("Enter").await;
    page.assert_path("/posts?q=ALGEBRA").await;
    page.assert_texts("#posts h2", &["Notes on the Engine"]).await;
    page.within(".tags").click_on("#software").await;
    page.assert_texts("#posts h2", &["The first compiler"]).await;
    page.go_back().await;
    page.assert_field("Search", "ALGEBRA").await;
}
