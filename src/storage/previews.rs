//! Images that stand for other files: the first page of a document, or a moment of a video.

use super::Storage;
use super::attachable::describe;
use super::blob::Blob;
use super::identify::HEAD;
use super::programs::{FfProgram, Program, unusable};
use super::records::home;
use super::variants::{Made, Variant, VariantRecord};
use super::variation::Variation;
use crate::app::App;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::monitoring;
use crate::record::{BoxFuture, Db};
use serde_json::json;
use std::ffi::OsString;
use std::future::Future;
use std::path::Path;
use std::time::Instant;

/// How long the longer side of such an image is: enough for all sizes that pages need.
const LONGEST: u32 = 2048;

/// What the table of the variants calls it. Those have the hash of what is done to the image.
const IMAGE: &str = "preview";

/// Where the [metadata](Blob::metadata) say how large it is, or `false` if there can't be one.
const PREVIEW: &str = "preview";

/// Makes images that stand for files which aren't images (`ActiveStorage::Previewer`).
///
/// noolara has some for [PDFs and videos](crate::storage#pdfs-and-videos). This one shows the covers
/// that are in music files:
///
/// ```no_run
/// use noolara::prelude::*;
/// use noolara::storage::Previewer;
/// use std::path::Path;
///
/// struct Covers;
///
/// impl Previewer for Covers {
///     fn accepts(&self, blob: &Blob) -> bool {
///         blob.content_type == "audio/mpeg"
///     }
///     async fn preview(&self, _: &Blob, file: &Path) -> Result<Vec<u8>> {
///         let mut command = tokio::process::Command::new("ffmpeg");
///         command.arg("-i").arg(file).args(["-map", "0:v", "-c", "copy", "-f", "image2pipe", "-"]);
///         let image = command.output().await?.stdout;
///         // This says that there's no use in trying it again.
///         if image.is_empty() { Err(Error::Status(422, "there is no cover in it".into())) } else { Ok(image) }
///     }
/// }
///
/// # fn f(app: Application) -> Application {
/// app.previewer(Covers)
/// # }
/// ```
pub trait Previewer: Send + Sync + 'static {
    /// Whether it can do something with such a file, judging by what is known about it.
    fn accepts(&self, blob: &Blob) -> bool;

    /// The content of the image: a PNG, JPEG, WebP or GIF. It's needed only once for each file, and
    /// kept for as long as that.
    fn preview(&self, blob: &Blob, file: &Path) -> impl Future<Output = Result<Vec<u8>>> + Send;
}

/// Any [`Previewer`], whatever its type.
pub(crate) trait AnyPreviewer: Send + Sync {
    fn accepts(&self, blob: &Blob) -> bool;
    fn preview<'a>(&'a self, blob: &'a Blob, file: &'a Path) -> BoxFuture<'a, Result<Vec<u8>>>;
}

impl<P: Previewer> AnyPreviewer for P {
    fn accepts(&self, blob: &Blob) -> bool {
        Previewer::accepts(self, blob)
    }
    fn preview<'a>(&'a self, blob: &'a Blob, file: &'a Path) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(Previewer::preview(self, blob, file))
    }
}

/// Those that noolara has.
pub(super) fn own(config: &Config) -> Vec<Box<dyn AnyPreviewer>> {
    let program = |name: &str| Program::new(config, name);
    let paths = &config.storage.paths;
    vec![
        Box::new(Poppler(program(&paths.pdftoppm))),
        Box::new(MuPdf(program(&paths.mutool))),
        Box::new(Ffmpeg(FfProgram::new(config, &paths.ffmpeg))),
    ]
}

/// Arguments of a program, with the path of a file among them.
fn arguments<const N: usize>(words: [&str; N], file: &Path) -> [OsString; N] {
    words.map(|word| if word == "FILE" { file.into() } else { word.into() })
}

/// The first page of a PDF, as Poppler draws it.
struct Poppler(Program);

impl Previewer for Poppler {
    fn accepts(&self, blob: &Blob) -> bool {
        blob.content_type == "application/pdf" && self.0.is_installed()
    }
    async fn preview(&self, _: &Blob, file: &Path) -> Result<Vec<u8>> {
        let longest = LONGEST.to_string();
        self.0.run(arguments(["-singlefile", "-cropbox", "-scale-to", &longest, "-png", "FILE"], file)).await
    }
}

/// The same with MuPDF.
struct MuPdf(Program);

impl Previewer for MuPdf {
    fn accepts(&self, blob: &Blob) -> bool {
        blob.content_type == "application/pdf" && self.0.is_installed()
    }
    async fn preview(&self, _: &Blob, file: &Path) -> Result<Vec<u8>> {
        let longest = LONGEST.to_string();
        self.0.run(arguments(["draw", "-F", "png", "-w", &longest, "-h", &longest, "-o", "-", "FILE", "1"], file)).await
    }
}

/// What a video shows a little after its beginning, because many begin with a black screen.
struct Ffmpeg(FfProgram);

impl Previewer for Ffmpeg {
    fn accepts(&self, blob: &Blob) -> bool {
        blob.is_video() && self.0.is_installed()
    }
    async fn preview(&self, _: &Blob, file: &Path) -> Result<Vec<u8>> {
        // The first picture where the scene changes or a new part begins, or else the first of all,
        // with the pixels as they are shown: not all videos have square ones.
        let filter = format!(
            "select=eq(n\\,0)+eq(key\\,1)+gt(scene\\,0.015),loop=loop=-1:size=2,trim=start_frame=1,\
             scale=iw*sar:ih,setsar=1,scale=min({LONGEST}\\,iw):min({LONGEST}\\,ih):force_original_aspect_ratio=decrease"
        );
        let one_picture = ["-an", "-sn", "-dn", "-vf", &filter, "-frames:v", "1"];
        let as_jpeg = ["-c:v", "mjpeg", "-q:v", "3", "-f", "image2pipe", "-nostdin", "-"];
        self.0.run(file, &[&one_picture[..], &as_jpeg].concat()).await
    }
}

/// The size of the image that stands for a file, as far as that is known.
pub(super) fn size_of(blob: &Blob) -> Option<(u32, u32)> {
    let known = |name: &str| blob.metadata.get(PREVIEW)?.get(name)?.as_u64()?.try_into().ok();
    known("width").zip(known("height")).or_else(|| {
        // That of a video is as large as what it shows.
        let plan = Variation::new().resize_to_limit(LONGEST, LONGEST).plan(blob.width()?, blob.height()?);
        Some(plan.canvas)
    })
}

impl Storage {
    fn previewer_for(&self, blob: &Blob) -> Option<&dyn AnyPreviewer> {
        if blob.metadata.get(PREVIEW) == Some(&false.into()) {
            return None;
        }
        self.previewers.iter().map(|previewer| &**previewer).find(|previewer| previewer.accepts(blob))
    }

    /// See [`Blob::is_previewable`].
    pub fn is_previewable(&self, blob: &Blob) -> bool {
        self.previewer_for(blob).is_some()
    }

    /// See [`Blob::preview`].
    pub fn preview(&self, blob: &Blob, variation: Variation) -> Result<Variant> {
        if !self.is_previewable(blob) {
            return Err(Error::msg(format!("there is no preview of {}, because it's {}", blob.filename, blob.content_type)));
        }
        Ok(Variant { blob: blob.clone(), variation })
    }

    /// The image that stands for a file which isn't one. It's made now if nobody has needed it before.
    pub(super) async fn image_of(&self, db: &Db, blob: &Blob) -> Result<VariantRecord> {
        self.once(&home(db), blob, IMAGE.into(), Box::pin(self.draw(db, blob))).await
    }

    async fn draw(&self, db: &Db, blob: &Blob) -> Result<Made> {
        let missing = || Error::Status(422, format!("there is no preview of {}", blob.filename));
        let previewer = self.previewer_for(blob).ok_or_else(missing)?;
        let seat = self.workshop.seat().await?;
        let file = self.local_file(blob).await?;
        let started = Instant::now();
        let image = previewer.preview(blob, &file).await.and_then(described);
        monitoring::publish("preview.storage", started, image.as_ref().err(), || json!({ "key": blob.key }));
        drop((file, seat));
        match &image {
            Ok(image) => drop(self.note(db, blob, [(PREVIEW, json!({ "width": image.width, "height": image.height }))]).await?),
            // Pages are going to show it as a file of which there are no images.
            Err(Error::Status(422, _)) => drop(self.note(db, blob, [(PREVIEW, false.into())]).await?),
            Err(_) => {}
        }
        image
    }
}

/// What a previewer has made.
fn described(content: Vec<u8>) -> Result<Made> {
    let image = describe(IMAGE, "", &content[..content.len().min(HEAD)], content.len() as u64);
    match (image.is_variable(), image.width().zip(image.height())) {
        (true, Some((width, height))) => {
            let extension = image.content_type.trim_start_matches("image/");
            Ok(Made { filename: format!("{IMAGE}.{extension}"), content_type: image.content_type, width, height, content })
        }
        _ => Err(unusable("its preview isn't an image")),
    }
}

impl Blob {
    /// Whether there can be an image that stands for the file: the first page of a PDF, or a moment of
    /// a video, if there are [programs](crate::storage#pdfs-and-videos) for that. It depends on the
    /// [`Previewer`]s of the app, and there is none for a file that they couldn't read.
    pub fn is_previewable(&self) -> bool {
        App::current().is_ok_and(|app| app.storage().is_previewable(self))
    }

    /// Whether pages can show an image for the file: a [variant](Self::variant) if it's an image
    /// itself, or else a [preview](Self::preview).
    pub fn is_representable(&self) -> bool {
        self.is_variable() || self.is_previewable()
    }

    /// An image that stands for the file, in any size: what a [variant](Self::variant) is for images.
    /// That's an error if there can be none, see [`is_previewable`](Self::is_previewable).
    pub fn preview(&self, variation: Variation) -> Result<Variant> {
        App::current()?.storage().preview(self, variation)
    }

    /// The [variant](Self::variant) of an image, or the [preview](Self::preview) of another file, if
    /// [there is one](Self::is_representable).
    pub fn representation(&self, variation: Variation) -> Result<Variant> {
        if self.is_variable() { self.variant(variation) } else { self.preview(variation) }
    }
}
