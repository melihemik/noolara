//! What people find on a page, or on a part of it, and what they do there.

use super::tab::Step;
use super::{At, Outcome, Window, keys};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::future::Future;
use std::panic::Location;
use std::path::Path;
use std::sync::Arc;

/// A page, or a part of it. It's looked up whenever something is done with it, so it doesn't matter if
/// it's replaced in the meantime.
#[derive(Clone)]
pub struct PagePart {
    window: Arc<Window>,
    path: Vec<Step>,
}

impl PagePart {
    pub(super) fn whole(window: Window) -> PagePart {
        PagePart { window: Arc::new(window), path: Vec::new() }
    }

    pub(super) fn window(&self) -> &Window {
        &self.window
    }

    /// The part for a CSS selector, which has to stand for one element: `within("#comments li:first-child")`.
    ///
    /// If that's an `iframe`, it's the page in there, as long as it belongs to the app.
    pub fn within(&self, selector: &str) -> PagePart {
        let step = Step { css: selector.to_string(), text: None };
        PagePart { window: self.window.clone(), path: self.path.iter().cloned().chain([step]).collect() }
    }

    /// Of all elements for the selector, the one in which people can read this:
    ///
    /// ```no_run
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) {
    /// # let page = client.browser().await;
    /// page.within("#comments li").with_text("Nice!").click_on("Delete").await;
    /// # }
    /// ```
    pub fn with_text(mut self, text: &str) -> PagePart {
        if let Some(step) = self.path.last_mut() {
            step.text = Some(text.to_string());
        }
        self
    }

    async fn ask(&self, question: &str, details: Value) -> Outcome<Value> {
        self.window.tab.ask(question, &self.path, details, self.window.patience()).await
    }

    /// Ask for something that is always there.
    pub(super) async fn read<T: DeserializeOwned>(&self, at: At, question: &str, details: Value) -> T {
        let answer = async { serde_json::from_value(self.ask(question, details).await?).map_err(|e| e.to_string()) };
        self.window.expect(at, answer).await
    }

    /// Wait until something is as it should be.
    pub(super) async fn insist(&self, at: At, question: &str, details: Value) {
        self.window.expect(at, async { self.ask(question, details).await.map(|_| ()) }).await
    }

    /// Click where the answer says, if there is one.
    async fn click_at(&self, at: At, question: &str, details: Value, count: u8) {
        let click = async {
            let point = self.ask(question, details).await?;
            if !point.is_null() {
                self.window.tab.click(&point, count).await?;
                self.window.tab.settle().await;
            }
            Ok(())
        };
        self.window.expect(at, click).await
    }

    /// Click on the link or button with this name (`click_link_or_button`).
    #[track_caller]
    pub fn click_on(&self, name: &str) -> impl Future<Output = ()> {
        self.click_at(Location::caller(), "click", json!([name]), 1)
    }

    /// Click on this part itself, whatever it is.
    #[track_caller]
    pub fn click(&self) -> impl Future<Output = ()> {
        self.click_there(Location::caller(), 1)
    }

    #[track_caller]
    pub fn double_click(&self) -> impl Future<Output = ()> {
        self.click_there(Location::caller(), 2)
    }

    async fn click_there(&self, at: At, count: u8) {
        let click = async {
            self.window.tab.click(&self.point().await?, count).await?;
            self.window.tab.settle().await;
            Ok(())
        };
        self.window.expect(at, click).await
    }

    /// Where the middle of this part is, once it can be seen.
    async fn point(&self) -> Outcome<Value> {
        self.ask("scroll", json!([])).await?;
        self.ask("point", json!([])).await
    }

    /// Move the mouse to this part.
    #[track_caller]
    pub fn hover(&self) -> impl Future<Output = ()> {
        self.window.expect(Location::caller(), async {
            self.window.tab.move_mouse(&self.point().await?).await?;
            self.window.tab.settle().await;
            Ok(())
        })
    }

    /// Drag this part to another one, and drop it in the middle of it. Both have to fit into the window.
    #[track_caller]
    pub fn drag_to(&self, target: &PagePart) -> impl Future<Output = ()> {
        self.window.expect(Location::caller(), async {
            target.ask("scroll", json!([])).await?;
            // This may move the target once more.
            let from = self.point().await?;
            let to = target.ask("point", json!([])).await?;
            self.window.tab.drag(&from, &to).await?;
            self.window.tab.settle().await;
            Ok(())
        })
    }

    /// Scroll until this part can be seen, for pages that go on when one gets there.
    #[track_caller]
    pub fn scroll_into_view(&self) -> impl Future<Output = ()> {
        self.window.expect(Location::caller(), async {
            self.ask("scroll", json!([])).await?;
            self.window.tab.settle().await;
            Ok(())
        })
    }

    /// Write a text into the field with this name, in place of the one that is there.
    ///
    /// Dates and times look like `2026-12-31T23:59`, whatever the browser shows, and colors like
    /// `#ff8800`.
    #[track_caller]
    pub fn fill_in(&self, name: &str, text: &str) -> impl Future<Output = ()> {
        self.window.expect(Location::caller(), async move {
            if self.ask("fill", json!([name, text])).await? == true {
                let events = if text.is_empty() { keys::shortcut("Delete")? } else { keys::typing(text) };
                self.window.tab.press(events).await?;
            }
            self.window.tab.settle().await;
            Ok(())
        })
    }

    /// Give the editor with this name some HTML, for a [text with formatting](crate::rich_text)
    /// (`fill_in_rich_text_area`).
    #[track_caller]
    pub fn fill_in_rich_text(&self, name: &str, html: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "fill_rich_text", json!([name, html]))
    }

    /// Choose an option of the list with this name: `select("Category", "Rust")`. If it can have
    /// several, they are added to each other.
    #[track_caller]
    pub fn select(&self, name: &str, option: &str) -> impl Future<Output = ()> {
        self.toggle_option(Location::caller(), json!([option, name, true]))
    }

    /// Take back one of several options.
    #[track_caller]
    pub fn unselect(&self, name: &str, option: &str) -> impl Future<Output = ()> {
        self.toggle_option(Location::caller(), json!([option, name, false]))
    }

    async fn toggle_option(&self, at: At, details: Value) {
        let toggle = async {
            self.ask("select", details).await?;
            self.window.tab.settle().await;
            Ok(())
        };
        self.window.expect(at, toggle).await
    }

    /// Put a tick into the checkbox with this name, unless it's there.
    #[track_caller]
    pub fn check(&self, name: &str) -> impl Future<Output = ()> {
        self.click_at(Location::caller(), "toggle", json!(["checkbox", name, true]), 1)
    }

    #[track_caller]
    pub fn uncheck(&self, name: &str) -> impl Future<Output = ()> {
        self.click_at(Location::caller(), "toggle", json!(["checkbox", name, false]), 1)
    }

    /// Choose the radio button with this name.
    #[track_caller]
    pub fn choose(&self, name: &str) -> impl Future<Output = ()> {
        self.click_at(Location::caller(), "toggle", json!(["radio", name, true]), 1)
    }

    /// Put a file into the field with this name: `attach_file("Avatar", "tests/files/ada.png")`.
    #[track_caller]
    pub fn attach_file(&self, name: &str, file: impl AsRef<Path>) -> impl Future<Output = ()> {
        self.attach(Location::caller(), name, vec![file])
    }

    /// The same for a field that takes several.
    #[track_caller]
    pub fn attach_files(&self, name: &str, files: impl IntoIterator<Item = impl AsRef<Path>>) -> impl Future<Output = ()> {
        self.attach(Location::caller(), name, files)
    }

    async fn attach(&self, at: At, name: &str, files: impl IntoIterator<Item = impl AsRef<Path>>) {
        let attach = async {
            let whole = |file: &Path| match std::path::absolute(file) {
                Ok(path) if path.is_file() => Ok(path.display().to_string()),
                _ => Err(format!("there is no file {}", file.display())),
            };
            let files = files.into_iter().map(|file| whole(file.as_ref())).collect::<Outcome<Vec<_>>>()?;
            self.window.tab.attach(name, &self.path, &files, self.window.patience()).await?;
            self.window.tab.settle().await;
            Ok(())
        };
        self.window.expect(at, attach).await
    }

    /// What people can read there, line by line. It's written as in the HTML, also if a style shows it
    /// in capital letters.
    #[track_caller]
    pub fn text(&self) -> impl Future<Output = String> {
        self.read(Location::caller(), "text", json!([]))
    }

    #[track_caller]
    pub fn html(&self) -> impl Future<Output = String> {
        self.read(Location::caller(), "html", json!([]))
    }

    /// An attribute of this part, if it has it: `page.within("nav a:first-child").attribute("href")`.
    #[track_caller]
    pub fn attribute(&self, name: &str) -> impl Future<Output = Option<String>> {
        self.read(Location::caller(), "attribute", json!([name]))
    }

    /// The value of the field with this name. For a list it's what people read there, and for a checkbox
    /// `on` or `off`.
    #[track_caller]
    pub fn value_of(&self, name: &str) -> impl Future<Output = String> {
        self.read(Location::caller(), "value", json!([name]))
    }

    /// How many elements there are for a CSS selector right now.
    #[track_caller]
    pub fn count(&self, selector: &str) -> impl Future<Output = usize> {
        self.read(Location::caller(), "count", json!([selector]))
    }

    /// What people can read in each of the elements for a CSS selector right now.
    #[track_caller]
    pub fn texts(&self, selector: &str) -> impl Future<Output = Vec<String>> {
        self.read(Location::caller(), "texts", json!([selector]))
    }

    /// Whether this can be read there right now.
    #[track_caller]
    pub fn has_text(&self, text: &str) -> impl Future<Output = bool> {
        self.read(Location::caller(), "has_text", json!([text]))
    }

    /// Wait until people can read this there. Spaces and line breaks don't matter.
    #[track_caller]
    pub fn assert_text(&self, text: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "text_is_there", json!([text]))
    }

    /// Wait until it's gone.
    #[track_caller]
    pub fn assert_no_text(&self, text: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "text_is_gone", json!([text]))
    }

    /// Wait until people can read these in the elements for a CSS selector, one in each:
    /// `assert_texts("#tasks li", &["Milk", "Bread"])`.
    #[track_caller]
    pub fn assert_texts(&self, selector: &str, texts: &[&str]) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "has_texts", json!([selector, texts]))
    }

    /// Wait until there is something for a CSS selector.
    #[track_caller]
    pub fn assert_selector(&self, selector: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "is_there", json!([selector]))
    }

    #[track_caller]
    pub fn assert_no_selector(&self, selector: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "is_gone", json!([selector]))
    }

    /// Wait until there are so many elements for a CSS selector.
    #[track_caller]
    pub fn assert_count(&self, selector: &str, count: usize) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "has_count", json!([selector, count]))
    }

    /// Wait until the field with this name has this [value](Self::value_of).
    #[track_caller]
    pub fn assert_field(&self, name: &str, value: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "has_value", json!([name, value]))
    }

    #[track_caller]
    pub fn assert_checked(&self, name: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "has_value", json!([name, "on"]))
    }

    #[track_caller]
    pub fn assert_unchecked(&self, name: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "has_value", json!([name, "off"]))
    }
}
