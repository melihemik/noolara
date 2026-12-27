//! What can be done to an image.

use serde::{Deserialize, Serialize};

/// A file format for variants of images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    /// For photos. What is transparent becomes white, unless there is a `background`.
    Jpeg,
    /// For drawings and screenshots. It keeps every detail, so files are large.
    Png,
    /// For both. Files are about a third smaller than those of the others.
    Webp,
}

impl ImageFormat {
    /// `jpeg`, `jpg`, `png` or `webp`
    pub fn parse(name: &str) -> Option<ImageFormat> {
        Some(match name.to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => ImageFormat::Jpeg,
            "png" => ImageFormat::Png,
            "webp" => ImageFormat::Webp,
            _ => return None,
        })
    }

    pub fn content_type(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Png => "image/png",
            ImageFormat::Webp => "image/webp",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Png => "png",
            ImageFormat::Webp => "webp",
        }
    }

    /// That of the original if there can be variants in it, and otherwise one that loses nothing.
    /// What stands for a video is a photo.
    pub(super) fn of_original(content_type: &str) -> ImageFormat {
        match content_type {
            "image/jpeg" => ImageFormat::Jpeg,
            "image/webp" => ImageFormat::Webp,
            video if video.starts_with("video/") => ImageFormat::Jpeg,
            _ => ImageFormat::Png,
        }
    }
}

/// How an image gets its new size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Resize {
    Limit,
    Fit,
    Fill,
    Pad,
}

/// What is done to an image to make a [`Variant`](super::Variant) of it.
///
/// ```
/// use noolara::storage::{ImageFormat, Variation};
///
/// let thumbnail = Variation::new().resize_to_fill(200, 200).format(ImageFormat::Webp).quality(70);
/// ```
///
/// Whatever the order in which it's written, first a photo is turned the way it was taken, and
/// then `crop`, `rotate` and the new size follow. Colours are converted to sRGB, and what cameras
/// add to photos, such as the place, is gone. Of an animation, only the first picture is used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Variation {
    #[serde(skip_serializing_if = "Option::is_none")]
    crop: Option<[u32; 4]>,
    /// Quarter turns, clockwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    turns: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resize: Option<(Resize, u32, u32)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) background: Option<[u8; 3]>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) grayscale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<ImageFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) quality: Option<u8>,
}

impl Variation {
    pub const fn new() -> Self {
        Variation { crop: None, turns: None, resize: None, background: None, grayscale: false, format: None, quality: None }
    }

    /// Only this part of the image.
    pub const fn crop(mut self, x: u32, y: u32, width: u32, height: u32) -> Self {
        self.crop = Some([x, y, width, height]);
        self
    }

    /// Turn it clockwise.
    ///
    /// # Panics
    ///
    /// Unless it's by 90, 180 or 270 degrees.
    pub const fn rotate(mut self, degrees: u32) -> Self {
        assert!(degrees.is_multiple_of(90), "images can only be turned by 90, 180 or 270 degrees");
        self.turns = Some((degrees / 90 % 4) as u8);
        self
    }

    /// Make it smaller, if it's larger than this. Its proportions stay. A side that doesn't matter
    /// is `u32::MAX`, or `none` in templates.
    pub const fn resize_to_limit(self, width: u32, height: u32) -> Self {
        self.resize(Resize::Limit, width, height)
    }

    /// Make it smaller or larger, so that it's as large as possible within this size.
    pub const fn resize_to_fit(self, width: u32, height: u32) -> Self {
        self.resize(Resize::Fit, width, height)
    }

    /// Make it exactly this size. What is too long is cut off on both sides.
    pub const fn resize_to_fill(self, width: u32, height: u32) -> Self {
        self.resize(Resize::Fill, width, height)
    }

    /// Make it exactly this size, with a `background` on the sides that are too short.
    pub const fn resize_and_pad(self, width: u32, height: u32) -> Self {
        self.resize(Resize::Pad, width, height)
    }

    const fn resize(mut self, how: Resize, width: u32, height: u32) -> Self {
        self.resize = Some((how, width, height));
        self
    }

    /// The colour behind transparent parts of an image: red, green and blue. Without it they stay
    /// transparent, except in the format JPEG, where they become white.
    pub const fn background(mut self, colour: [u8; 3]) -> Self {
        self.background = Some(colour);
        self
    }

    /// Without colours.
    pub const fn grayscale(mut self) -> Self {
        self.grayscale = true;
        self
    }

    /// The format of the file. Without it, it's that of the original, JPEG for a video, or PNG if that
    /// is none of these.
    pub const fn format(mut self, format: ImageFormat) -> Self {
        self.format = Some(format);
        self
    }

    /// How much of the details of a JPEG or WebP stays, from 1 to 100: 80 by default.
    pub const fn quality(mut self, quality: u8) -> Self {
        self.quality = Some(quality);
        self
    }

    pub(super) fn format_of(&self, original: &str) -> ImageFormat {
        self.format.unwrap_or_else(|| ImageFormat::of_original(original))
    }

    /// What has to be done to an image of this size.
    pub(super) fn plan(&self, width: u32, height: u32) -> Plan {
        let mut size = (width.max(1), height.max(1));
        let crop = self.crop.map(|[x, y, width, height]| {
            // At least one pixel is left, wherever that is.
            let (x, y) = (x.min(size.0 - 1), y.min(size.1 - 1));
            size = (width.clamp(1, size.0 - x), height.clamp(1, size.1 - y));
            (x, y, size.0, size.1)
        });
        let turns = self.turns.unwrap_or_default();
        if turns % 2 == 1 {
            size = (size.1, size.0);
        }
        let mut plan = Plan { crop, turns, part: (0.0, 0.0, size.0.into(), size.1.into()), scaled: size, canvas: size };
        let Some((how, width, height)) = self.resize else { return plan };
        let (from_width, from_height) = (f64::from(size.0), f64::from(size.1));
        // A side that doesn't matter follows the other one.
        let by = |to: u32, from: f64| if to == u32::MAX { f64::INFINITY } else { f64::from(to.max(1)) / from };
        let (across, down) = (by(width, from_width), by(height, from_height));
        let scale = |factor: f64| {
            let side = |from: f64| (from * factor).round().clamp(1.0, f64::from(u32::MAX - 1)) as u32;
            (side(from_width), side(from_height))
        };
        let factor = across.min(down);
        match how {
            _ if factor.is_infinite() => {}
            Resize::Limit => plan.scaled = scale(factor.min(1.0)),
            Resize::Fill if across.is_finite() && down.is_finite() => {
                plan.scaled = (width.max(1), height.max(1));
                let larger = across.max(down);
                let (part_width, part_height) = (f64::from(plan.scaled.0) / larger, f64::from(plan.scaled.1) / larger);
                plan.part = ((from_width - part_width) / 2.0, (from_height - part_height) / 2.0, part_width, part_height);
            }
            _ => plan.scaled = scale(factor),
        }
        plan.canvas = match how {
            Resize::Pad if across.is_finite() && down.is_finite() => (width.max(1), height.max(1)),
            _ => plan.scaled,
        };
        plan
    }
}

/// The steps from one size to another.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Plan {
    pub crop: Option<(u32, u32, u32, u32)>,
    pub turns: u8,
    /// What is used of the image after these two: x, y, width and height.
    pub part: (f64, f64, f64, f64),
    /// The size that the part gets.
    pub scaled: (u32, u32),
    /// The size of the whole result.
    pub canvas: (u32, u32),
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANY: u32 = u32::MAX;

    fn size(variation: Variation, width: u32, height: u32) -> (u32, u32) {
        variation.plan(width, height).canvas
    }

    #[test]
    fn sizes() {
        let new = Variation::new;
        assert_eq!(size(new(), 4000, 3000), (4000, 3000));
        for (variation, large, small, tall) in [
            (new().resize_to_limit(200, 200), (200, 150), (40, 30), (50, 200)),
            (new().resize_to_fit(200, 200), (200, 150), (200, 150), (50, 200)),
            (new().resize_to_fill(200, 200), (200, 200), (200, 200), (200, 200)),
            (new().resize_and_pad(200, 200), (200, 200), (200, 200), (200, 200)),
            // One side is enough.
            (new().resize_to_limit(200, ANY), (200, 150), (40, 30), (200, 800)),
            (new().resize_to_fit(ANY, 60), (80, 60), (80, 60), (15, 60)),
            (new().resize_to_fill(ANY, 60), (80, 60), (80, 60), (15, 60)),
            (new().resize_and_pad(20, ANY), (20, 15), (20, 15), (20, 80)),
            (new().resize_to_fit(ANY, ANY), (4000, 3000), (40, 30), (1000, 4000)),
            (new().rotate(90).resize_to_limit(200, 200), (150, 200), (30, 40), (200, 50)),
            (new().rotate(540).resize_to_limit(200, 200), (200, 150), (40, 30), (50, 200)),
            (new().crop(10, 0, 20, 90), (20, 90), (20, 30), (20, 90)),
            // Something is always left.
            (new().crop(9999, 9999, 0, 0), (1, 1), (1, 1), (1, 1)),
            (new().resize_to_fit(0, 0), (1, 1), (1, 1), (1, 1)),
        ] {
            assert_eq!([size(variation, 4000, 3000), size(variation, 40, 30), size(variation, 1000, 4000)], [large, small, tall]);
        }
        assert_eq!(size(new().resize_to_limit(100, 100), 10_000, 3), (100, 1));
    }

    #[test]
    fn what_is_cut_off() {
        let plan = Variation::new().resize_to_fill(100, 100).plan(400, 200);
        assert_eq!((plan.part, plan.scaled), ((100.0, 0.0, 200.0, 200.0), (100, 100)));
        let plan = Variation::new().resize_to_fill(100, 50).plan(100, 100);
        assert_eq!(plan.part, (0.0, 25.0, 100.0, 50.0));
        let plan = Variation::new().resize_and_pad(100, 100).plan(400, 200);
        assert_eq!((plan.part, plan.scaled, plan.canvas), ((0.0, 0.0, 400.0, 200.0), (100, 50), (100, 100)));
    }

    /// The address of a variant has to stay the same.
    #[test]
    fn as_json() {
        let variation = Variation::new().quality(70).format(ImageFormat::Webp).resize_to_limit(100, 200);
        let json = r#"{"resize":["limit",100,200],"format":"webp","quality":70}"#;
        assert_eq!(serde_json::to_string(&variation).unwrap(), json);
        assert_eq!(serde_json::from_str::<Variation>(json).unwrap(), variation);
        let all = Variation::new().crop(1, 2, 3, 4).rotate(270).resize_and_pad(5, 6).background([7, 8, 9]).grayscale();
        let json = r#"{"crop":[1,2,3,4],"turns":3,"resize":["pad",5,6],"background":[7,8,9],"grayscale":true}"#;
        assert_eq!(serde_json::to_string(&all).unwrap(), json);
        assert_eq!(serde_json::to_string(&Variation::new()).unwrap(), "{}");
        assert_eq!((ImageFormat::parse("JPG"), ImageFormat::parse("gif")), (Some(ImageFormat::Jpeg), None));
    }
}
