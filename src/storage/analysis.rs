//! What is known about a file after somebody has looked at all of it: how long a video is, for example.

use super::Storage;
use super::blob::{Blob, Metadata};
use super::programs::{FfProgram, unusable};
use super::records::home;
use crate::app::App;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::monitoring;
use crate::record::{BoxFuture, Db, Record};
use crate::support::StringExt;
use chrono::Duration;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::time::Instant;

/// Where the [metadata](Blob::metadata) say that this was done.
const ANALYZED: &str = "analyzed";

/// Finds out more about files than their beginning tells (`ActiveStorage::Analyzer`).
///
/// noolara has one for [videos and sounds](crate::storage#pdfs-and-videos). This one counts the lines
/// of texts:
///
/// ```no_run
/// use noolara::prelude::*;
/// use noolara::storage::{Analyzer, Metadata};
/// use std::path::Path;
///
/// struct Lines;
///
/// impl Analyzer for Lines {
///     fn accepts(&self, blob: &Blob) -> bool {
///         blob.is_text()
///     }
///     async fn analyze(&self, _: &Blob, file: &Path) -> Result<Metadata> {
///         let lines = tokio::fs::read_to_string(file).await?.lines().count();
///         Ok(Metadata::from_iter([("lines", lines)]))
///     }
/// }
///
/// # fn f(app: Application) -> Application {
/// app.analyzer(Lines)
/// # }
/// ```
///
/// Later, this is in `blob.metadata`: `{{ document.metadata.lines }}`.
pub trait Analyzer: Send + Sync + 'static {
    /// Whether it can say something about such a file, judging by what is known about it.
    fn accepts(&self, blob: &Blob) -> bool;

    /// What to add to the [`metadata`](Blob::metadata).
    fn analyze(&self, blob: &Blob, file: &Path) -> impl Future<Output = Result<Metadata>> + Send;
}

/// Any [`Analyzer`], whatever its type.
pub(crate) trait AnyAnalyzer: Send + Sync {
    fn accepts(&self, blob: &Blob) -> bool;
    fn analyze<'a>(&'a self, blob: &'a Blob, file: &'a Path) -> BoxFuture<'a, Result<Metadata>>;
}

impl<A: Analyzer> AnyAnalyzer for A {
    fn accepts(&self, blob: &Blob) -> bool {
        Analyzer::accepts(self, blob)
    }
    fn analyze<'a>(&'a self, blob: &'a Blob, file: &'a Path) -> BoxFuture<'a, Result<Metadata>> {
        Box::pin(Analyzer::analyze(self, blob, file))
    }
}

/// Those that noolara has.
pub(super) fn own(config: &Config) -> Vec<Box<dyn AnyAnalyzer>> {
    vec![Box::new(Ffprobe(FfProgram::new(config, &config.storage.paths.ffprobe)))]
}

/// Videos and sounds.
struct Ffprobe(FfProgram);

impl Analyzer for Ffprobe {
    fn accepts(&self, blob: &Blob) -> bool {
        (blob.is_video() || blob.is_audio()) && self.0.is_installed()
    }

    async fn analyze(&self, blob: &Blob, file: &Path) -> Result<Metadata> {
        let found = self.0.run(file, &["-print_format", "json", "-show_streams", "-show_format"]).await?;
        let recording: Recording = serde_json::from_slice(&found).map_err(|_| unusable("nobody understands it"))?;
        Ok(if blob.is_video() { recording.as_video() } else { recording.as_sound() })
    }
}

/// What ffprobe says about a file.
#[derive(Deserialize)]
#[serde(default)]
#[derive(Default)]
struct Recording {
    streams: Vec<Stream>,
    format: Format,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Stream {
    codec_type: String,
    width: Option<u32>,
    height: Option<u32>,
    sample_aspect_ratio: String,
    sample_rate: String,
    disposition: BTreeMap<String, i64>,
    side_data_list: Vec<SideData>,
    tags: BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SideData {
    rotation: Option<f64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Format {
    duration: String,
    bit_rate: String,
    tags: BTreeMap<String, String>,
}

impl Recording {
    /// The first of this type. The cover of an album is a video, too, but doesn't count.
    fn stream(&self, kind: &str) -> Option<&Stream> {
        let is_cover = |stream: &Stream| stream.disposition.get("attached_pic") == Some(&1);
        self.streams.iter().find(|stream| stream.codec_type == kind && !is_cover(stream))
    }

    /// In seconds.
    fn duration(&self) -> Option<Value> {
        let seconds: f64 = self.format.duration.parse().ok()?;
        (seconds.is_finite() && seconds >= 0.0).then(|| ((seconds * 1000.0).round() / 1000.0).into())
    }

    fn as_video(&self) -> Metadata {
        let (picture, mut found) = (self.stream("video"), Metadata::default());
        if let Some((width, height)) = picture.and_then(Stream::size) {
            found.extend([("width".into(), width.into()), ("height".into(), height.into())]);
        }
        found.extend(self.duration().map(|duration| ("duration".into(), duration)));
        found.extend([("video".into(), picture.is_some().into()), ("audio".into(), self.stream("audio").is_some().into())]);
        found
    }

    fn as_sound(&self) -> Metadata {
        const TAGS: [&str; 6] = ["title", "artist", "album", "track", "date", "genre"];
        let number = |text: &str| text.parse::<u64>().ok().map(Value::from);
        let sound = self.stream("audio");
        let named = [
            ("duration", self.duration()),
            ("bit_rate", number(&self.format.bit_rate)),
            ("sample_rate", sound.and_then(|sound| number(&sound.sample_rate))),
        ];
        let mut found = Metadata::from_iter(named.into_iter().filter_map(|(name, value)| Some((name, value?))));
        // Some formats have them in one place, and some in the other. They are what somebody has
        // written, so they may be anything.
        let all = self.format.tags.iter().chain(sound.into_iter().flat_map(|sound| &sound.tags));
        let known = all.filter(|(name, text)| TAGS.contains(&name.to_ascii_lowercase().as_str()) && !text.trim().is_empty());
        let tags: BTreeMap<_, _> = known.map(|(name, text)| (name.to_ascii_lowercase(), tidy(text))).collect();
        if !tags.is_empty() {
            found.insert("tags".into(), json!(tags));
        }
        found
    }
}

fn tidy(text: &str) -> String {
    text.replace(char::is_control, " ").squish().truncate(200)
}

impl Stream {
    /// How large it is on a screen: some are recorded lying on their side, or with pixels that aren't
    /// square.
    fn size(&self) -> Option<(u32, u32)> {
        let (width, height) = (self.width.filter(|width| *width > 0)?, self.height.filter(|height| *height > 0)?);
        let ratio = self.sample_aspect_ratio.split_once(':').and_then(|(x, y)| Some(x.parse::<f64>().ok()? / y.parse::<f64>().ok()?));
        let ratio = ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0).unwrap_or(1.0);
        let width = ((f64::from(width) * ratio) as u32).max(1);
        let turned = self.side_data_list.iter().find_map(|data| data.rotation).or_else(|| self.tags.get("rotate")?.parse().ok());
        let is_on_its_side = turned.is_some_and(|degrees| (degrees.abs() % 180.0 - 90.0).abs() < 45.0);
        Some(if is_on_its_side { (height, width) } else { (width, height) })
    }
}

impl Storage {
    fn analyzer_for(&self, blob: &Blob) -> Option<&dyn AnyAnalyzer> {
        self.analyzers.iter().map(|analyzer| &**analyzer).find(|analyzer| analyzer.accepts(blob))
    }

    /// Whether there is more to say about a file than what is known already.
    pub(super) fn needs_analysis(&self, blob: &Blob) -> bool {
        !blob.is_analyzed() && self.analyzer_for(blob).is_some()
    }

    /// See [`Blob::analyze`].
    pub(super) async fn analyze(&self, db: &Db, blob: &Blob) -> Result<Blob> {
        let mut found = Metadata::default();
        if let Some(analyzer) = self.analyzer_for(blob) {
            let file = self.local_file(blob).await?;
            let started = Instant::now();
            let answer = analyzer.analyze(blob, &file).await;
            monitoring::publish("analyze.storage", started, answer.as_ref().err(), || json!({ "key": blob.key }));
            found = answer?;
        }
        found.insert(ANALYZED.into(), true.into());
        self.note(db, blob, found.0).await
    }

    /// Add something to what is known about a file. Somebody else may do the same at this moment.
    pub(super) async fn note(&self, db: &Db, blob: &Blob, more: impl IntoIterator<Item = (impl Into<String>, Value)>) -> Result<Blob> {
        let more = Metadata::from_iter(more);
        let id = blob.id.ok_or_else(|| Error::msg(format!("{} isn't saved", blob.filename)))?;
        let change = async move |tx: Db| {
            let mut blob = Blob::query().lock().find(&tx, id).await?;
            blob.metadata.extend(more.0);
            blob.save(&tx).await?;
            Ok(blob)
        };
        home(db).transaction(change).await
    }
}

impl Blob {
    /// How long a video or sound is, if somebody has [found that out](Self::analyze).
    pub fn duration(&self) -> Option<Duration> {
        let seconds = self.metadata.get("duration")?.as_f64()?;
        Duration::try_milliseconds((seconds * 1000.0).round() as i64)
    }

    /// Whether [`analyze`](Self::analyze) has looked at the file.
    pub fn is_analyzed(&self) -> bool {
        self.metadata.get(ANALYZED) == Some(&true.into())
    }

    /// Let an [`Analyzer`] look at the file, and add what it says to the [`metadata`](Self::metadata):
    /// for a video its `width`, `height` and `duration` in seconds, and whether it has `video` and
    /// `audio`; for a sound the `duration`, `bit_rate`, `sample_rate` and `tags`.
    ///
    /// A job does that for all files that are attached to a record.
    pub async fn analyze(&mut self, db: &Db) -> Result<()> {
        *self = App::of(db)?.storage().analyze(db, self).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(answer: Value) -> Recording {
        serde_json::from_value(answer).unwrap()
    }

    #[test]
    fn videos() {
        let stream = |more: Value| {
            let mut stream = json!({ "codec_type": "video", "width": 720, "height": 576, "sample_aspect_ratio": "1:1", "index": 0 });
            stream.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            read(json!({ "streams": [stream, { "codec_type": "audio", "sample_rate": "44100" }], "format": { "duration": "12.34567" } }))
        };
        let video = stream(json!({})).as_video();
        assert_eq!(json!(video), json!({ "width": 720, "height": 576, "duration": 12.346, "video": true, "audio": true }));
        for (more, size) in [
            (json!({ "sample_aspect_ratio": "64:45" }), (1024, 576)),
            (json!({ "sample_aspect_ratio": "0:1" }), (720, 576)),
            (json!({ "sample_aspect_ratio": "N/A" }), (720, 576)),
            (json!({ "side_data_list": [{ "side_data_type": "Other" }, { "rotation": -90 }] }), (576, 720)),
            (json!({ "side_data_list": [{ "rotation": 180 }] }), (720, 576)),
            (json!({ "tags": { "rotate": "270" } }), (576, 720)),
            (json!({ "sample_aspect_ratio": "64:45", "tags": { "rotate": "90" } }), (576, 1024)),
        ] {
            assert_eq!(stream(more.clone()).stream("video").unwrap().size(), Some(size), "{more}");
        }
        assert_eq!(json!(read(json!({ "format": { "duration": "N/A" } })).as_video()), json!({ "video": false, "audio": false }));
    }

    #[test]
    fn sounds() {
        let cover = json!({ "codec_type": "video", "width": 600, "height": 600, "disposition": { "attached_pic": 1 } });
        let sound = json!({ "codec_type": "audio", "sample_rate": "48000", "tags": { "GENRE": "Jazz", "encoder": "Lavc" } });
        let tags = json!({ "title": " So\u{0}What\n", "Artist": "a".repeat(300), "date": " ", "lyrics": "la la la" });
        let song = read(json!({ "streams": [cover, sound], "format": { "duration": "2.0", "bit_rate": "64889", "tags": tags } }));
        let artist = format!("{}...", "a".repeat(197));
        let expected = json!({ "duration": 2.0, "bit_rate": 64889, "sample_rate": 48000,
            "tags": { "artist": artist, "genre": "Jazz", "title": "So What" } });
        assert_eq!(json!(song.as_sound()), expected);
        assert_eq!(json!(song.as_video())["video"], false);
        assert_eq!(json!(read(json!({})).as_sound()), json!({}));
    }

    #[test]
    fn durations() {
        let blob = |duration: Value| Blob { metadata: Metadata::from_iter([("duration", duration)]), ..Default::default() };
        assert_eq!(blob(json!(12.3456)).duration(), Some(Duration::milliseconds(12_346)));
        assert_eq!((blob(json!("12")).duration(), Blob::default().duration()), (None, None));
    }
}
