//! What other programs show of PDFs and videos, and know about them. What isn't installed isn't
//! tested, unless `TEST_PREVIEWS` says that everything has to be there.
#![cfg(feature = "images")]

mod support;

use image::{DynamicImage, GenericImageView};
use noolara::config::{Config, Environment, StoragePaths};
use noolara::prelude::*;
use noolara::storage::{AnalyzeJob, Memory, Variation};
use noolara::testing::TestClient;
use serde_json::json;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Document {
    id: Id,
    #[has_one_attached(variant(name = "small", resize_to_limit = [150, 150], preprocessed))]
    file: HasOneAttached,
}
impl Model for Document {}

struct CreateDocuments;
impl Migration for CreateDocuments {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn name(&self) -> &'static str {
        "CreateDocuments"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("documents", |_| {});
    }
}

fn is_installed(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let is_there = std::env::split_paths(&path).any(|directory| directory.join(program).is_file());
    let is_required = std::env::var("TEST_PREVIEWS").is_ok_and(|value| !value.is_empty());
    assert!(is_there || !is_required, "{program} isn't installed");
    if !is_there {
        eprintln!("{program} isn't installed, so nobody tests what it does");
    }
    is_there
}

/// An app that may use these programs.
struct Site {
    client: TestClient,
    dir: TempDir,
}

impl Site {
    async fn new(test: &str, paths: StoragePaths) -> Site {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(Environment::Test);
        config.root = dir.path().to_path_buf();
        config.database.url = String::new();
        config.storage.paths = paths;
        config.views.reload = true;
        let app = Application::with_config(config)
            .database(support::database(&format!("previews_{test}")).await)
            .migrations(vec![Box::new(CreateDocuments)])
            .storage_service("memory", Memory::default())
            .routes(|r| {
                r.get("/documents/:id", |c: Context| async move {
                    let document = Document::query().includes("file").find(c.db()?, c.id()?).await?;
                    c.render("document", context! { document })
                });
            });
        let client = TestClient::build(app).await.unwrap();
        client.app().migrate().await.unwrap();
        Site { client, dir }
    }

    fn db(&self) -> &Db {
        self.client.db()
    }

    /// Attach a file, and do what is to be done with new ones.
    async fn document(&self, file: Attachable) -> Document {
        let document = Document::create(self.db(), Document { file: file.into(), ..Default::default() }).await.unwrap();
        while self.client.app().jobs().perform_enqueued().await.unwrap() > 0 {}
        Document::query().includes("file").find(self.db(), document.id.unwrap()).await.unwrap()
    }

    async fn page(&self, document: &Document, template: &str) -> String {
        let views = self.dir.path().join("app/views");
        std::fs::create_dir_all(&views).unwrap();
        std::fs::write(views.join("document.html"), template).unwrap();
        self.client.get(&format!("/documents/{}", document.id)).await.assert_ok().body
    }

    async fn show(&self, blob: &Blob, variation: Variation) -> DynamicImage {
        image::load_from_memory(&blob.preview(variation).unwrap().download(self.db()).await.unwrap()).unwrap()
    }
}

/// The colour at a place: 0 is on the left or at the top, and 1 on the other side.
fn colour(image: &DynamicImage, x: f64, y: f64) -> &'static str {
    let (width, height) = image.dimensions();
    let at = |part: f64, size: u32| ((part * f64::from(size)) as u32).min(size - 1);
    match image.get_pixel(at(x, width), at(y, height)).0 {
        [200..=255, 0..60, 0..60, _] => "red",
        [200..=255, 200..=255, 200..=255, _] => "white",
        [0..60, 0..60, 0..60, _] => "black",
        other => panic!("{other:?} at {x}, {y}"),
    }
}

/// One page with 300 x 200 points, red in its lower left quarter.
fn pdf(more: &str) -> Vec<u8> {
    let drawing = "1 0 0 rg 0 0 150 100 re f";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << >> {more} >>"),
        format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()),
    ];
    let (mut text, mut places) = ("%PDF-1.4\n".to_string(), String::new());
    for (index, object) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", text.len());
        text += &format!("{} 0 obj\n{object}\nendobj\n", index + 1);
    }
    let start = text.len();
    text += &format!("xref\n0 5\n0000000000 65535 f \n{places}trailer << /Size 5 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n");
    text.into_bytes()
}

#[tokio::test]
async fn first_pages_of_pdfs() {
    for program in ["pdftoppm", "mutool"].into_iter().filter(|program| is_installed(program)) {
        let mut paths = StoragePaths::none();
        *(if program == "mutool" { &mut paths.mutool } else { &mut paths.pdftoppm }) = program.into();
        let site = Site::new(program, paths).await;
        let document = site.document(Attachable::new("a.pdf", pdf(""))).await;
        let blob = document.file.required().unwrap().blob();
        assert!(!blob.is_variable() && blob.is_representable() && !blob.is_analyzed());

        let small = site.show(blob, Variation::new().resize_to_limit(150, 150)).await;
        assert_eq!((small.width(), small.height()), (150, 100), "{program}");
        let corners = [(0.1, 0.1), (0.9, 0.1), (0.1, 0.9), (0.9, 0.9)];
        assert_eq!(corners.map(|(x, y)| colour(&small, x, y)), ["white", "white", "red", "white"], "{program}");
        let large = site.show(blob, Variation::new()).await;
        assert!(large.width() == 2048 && (1365..=1366).contains(&large.height()), "{program}: {:?}", large.dimensions());
        let page = "{% set file = document.file.representation('small') %}{{ file.filename }} {{ file.width }}x{{ file.height }}";
        assert_eq!(site.page(&document, page).await, "a.png 150x100");

        // A page that is shown lying on its side, and only a part of it.
        let turned = site.document(Attachable::new("a.pdf", pdf("/Rotate 90 /CropBox [100 0 300 200]"))).await;
        let small = site.show(turned.file.required().unwrap(), Variation::new().resize_to_limit(150, 150)).await;
        assert_eq!((small.width(), small.height()), (150, 150), "{program}");
        assert_eq!(corners.map(|(x, y)| colour(&small, x, y)), ["red", "white", "white", "white"], "{program}");

        let broken = site.document(Attachable::new("a.pdf", "%PDF-1.4\nThis is not a PDF")).await;
        let blob = broken.file.required().unwrap().blob();
        assert_eq!((blob.is_previewable(), blob.metadata.get("preview")), (false, Some(&json!(false))), "{program}");
        assert_eq!(site.page(&broken, "{{ document.file.preview('small') is none }}").await, "true");
    }
    let site = Site::new("no_program", StoragePaths::none()).await;
    let document = site.document(Attachable::new("a.pdf", pdf(""))).await;
    assert!(!document.file.required().unwrap().is_representable());
}

/// Let FFmpeg write a file.
fn record(dir: &Path, name: &str, arguments: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    let output = Command::new("ffmpeg").args(arguments.split_whitespace()).arg(&path).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    path
}

#[tokio::test]
async fn videos_and_sounds() {
    if !is_installed("ffmpeg") || !is_installed("ffprobe") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let site = Site::new("videos", StoragePaths::default()).await;
    let black = "-f lavfi -i color=black:size=64x48:rate=10:duration=0.5";
    let red = "-f lavfi -i color=red:size=64x48:rate=10:duration=1";
    let tone = "-f lavfi -i sine=frequency=440:duration=1.5";
    let codec = "-c:v mpeg4 -q:v 2 -c:a aac";

    // It isn't the black beginning that stands for it. The service gives its file to the programs.
    let concat = "-filter_complex [0:v][1:v]concat=n=2:v=1:a=0[v] -map [v] -map 2:a";
    let film = record(dir.path(), "film.mp4", &format!("{black} {red} {tone} {concat} {codec}"));
    let document = site.document(Attachable::from_path(&film).await.unwrap()).await;
    let blob = document.file.required().unwrap().blob();
    assert_eq!((blob.content_type.as_str(), blob.service_name.as_str()), ("video/mp4", "local"));
    let known = json!(blob.metadata);
    assert_eq!((&known["width"], &known["height"], &known["video"], &known["audio"]), (&json!(64), &json!(48), &json!(true), &json!(true)));
    assert!((1.4..1.7).contains(&known["duration"].as_f64().unwrap()), "{known}");
    assert_eq!((blob.is_analyzed(), &known["preview"]), (true, &json!({ "width": 64, "height": 48 })));
    let shown = site.show(blob, Variation::new()).await;
    assert_eq!((shown.width(), shown.height(), colour(&shown, 0.5, 0.5)), (64, 48, "red"));
    let page = "{{ video_tag(document.file, poster=document.file.preview('small'), controls=true) }}\n{{ document.file.duration }}";
    let page = site.page(&document, page).await;
    assert!(page.contains(" poster=\"/storage/representations/") && page.contains("/film.jpg\"") && page.contains("\n1.5"), "{page}");

    // Pixels that are twice as wide as they are high, and a service that has no files of its own.
    let wide = record(dir.path(), "wide.mkv", &format!("{red} -vf setsar=2 {codec}"));
    let document = site.document(Attachable::from_path(&wide).await.unwrap().with_service("memory")).await;
    let blob = document.file.required().unwrap().blob();
    let known = json!(blob.metadata);
    assert_eq!((&known["width"], &known["height"], &known["audio"]), (&json!(128), &json!(48), &json!(false)));
    let shown = site.show(blob, Variation::new()).await;
    assert_eq!((shown.width(), shown.height(), colour(&shown, 0.9, 0.9)), (128, 48, "red"));

    let song = record(dir.path(), "song.flac", &format!("{tone} -metadata title=Tone -metadata artist=Ada"));
    let document = site.document(Attachable::from_path(&song).await.unwrap()).await;
    let blob = document.file.required().unwrap().blob();
    let known = json!(blob.metadata);
    assert_eq!((&known["sample_rate"], &known["tags"]), (&json!(44100), &json!({ "title": "Tone", "artist": "Ada" })));
    assert_eq!((blob.duration(), blob.is_representable()), (Some(chrono::Duration::milliseconds(1500)), false));

    // This wants to show another file of the computer.
    let list = format!("#EXTM3U\n#EXTINF:1.0,\nfile:{}\n#EXT-X-ENDLIST\n", film.display());
    let document =
        Document::create(site.db(), Document { file: Attachable::new("a.mp4", list).into(), ..Default::default() }).await.unwrap();
    assert_eq!(site.client.app().jobs().enqueued_of::<AnalyzeJob>().len(), 1);
    while site.client.app().jobs().perform_enqueued().await.unwrap() > 0 {}
    let blob = Blob::find(site.db(), document.file.required().unwrap().blob().id.unwrap()).await.unwrap();
    assert_eq!((blob.is_analyzed(), blob.is_representable(), json!(blob.metadata)), (false, false, json!({ "preview": false })));
}
