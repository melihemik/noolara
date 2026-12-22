//! The work on the pixels of an image.

use super::variation::{ImageFormat, Variation};
use crate::error::{Error, Result};
use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::png::{self, PngEncoder};
use image::metadata::Orientation;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageEncoder, ImageReader, Limits, Rgba, RgbaImage, imageops};
use moxcms::{ColorProfile, Layout, TransformOptions};
use std::fmt::Display;
use std::io::Cursor;

/// An image that is made from another one.
pub(super) struct Made {
    pub content: Vec<u8>,
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
}

/// Something that no other attempt is going to change.
fn failed(reason: impl Display) -> Error {
    Error::Status(422, format!("the image can't be used: {reason}"))
}

/// Make a variant of an image. This takes a while.
pub(super) fn transform(content: &[u8], content_type: &str, variation: &Variation, max_pixels: u64) -> Result<Made> {
    let (image, profile) = read(content, content_type, max_pixels)?;
    let plan = variation.plan(image.width(), image.height());
    if u64::from(plan.canvas.0) * u64::from(plan.canvas.1) > max_pixels {
        return Err(failed(format!("a variant of {} x {} pixels is too large", plan.canvas.0, plan.canvas.1)));
    }
    let image = match plan.crop {
        Some((x, y, width, height)) => image.crop_imm(x, y, width, height),
        None => image,
    };
    let image = match plan.turns {
        1 => image.rotate90(),
        2 => image.rotate180(),
        3 => image.rotate270(),
        _ => image,
    };
    let mut image = scale(image, plan.part, plan.scaled)?;
    if let Some(profile) = profile {
        image = to_srgb(image, &profile);
    }
    if variation.grayscale {
        image = image.grayscale();
    }
    let format = variation.format_of(content_type);
    let image = finish(image, plan.canvas, variation.background, format);
    let content = write(&image, format, variation.quality.unwrap_or(80).clamp(1, 100))?;
    Ok(Made { content, format, width: image.width(), height: image.height() })
}

/// The image the right way up, and its colour profile.
fn read(content: &[u8], content_type: &str, max_pixels: u64) -> Result<(DynamicImage, Option<Vec<u8>>)> {
    let format = image::ImageFormat::from_mime_type(content_type).ok_or_else(|| failed(format!("nobody knows {content_type}")))?;
    let mut decoder = ImageReader::with_format(Cursor::new(content), format).into_decoder().map_err(failed)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(failed(format!("{width} x {height} pixels are too many")));
    }
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(max_pixels.saturating_mul(8));
    decoder.set_limits(limits).map_err(failed)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let profile = decoder.icc_profile().ok().flatten();
    let mut image = DynamicImage::from_decoder(decoder).map_err(failed)?;
    image.apply_orientation(orientation);
    Ok((image, profile))
}

/// Give a part of an image another size.
fn scale(image: DynamicImage, part: (f64, f64, f64, f64), (width, height): (u32, u32)) -> Result<DynamicImage> {
    if part == (0.0, 0.0, width.into(), height.into()) && image.dimensions() == (width, height) {
        return Ok(image);
    }
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3)).crop(part.0, part.1, part.2, part.3);
    let mut scaled = DynamicImage::new(width, height, image.color());
    Resizer::new().resize(&image, &mut scaled, &options).map_err(failed)?;
    Ok(scaled)
}

/// The colours as browsers understand them without the profile. If that one is broken, or meant
/// for something else, they stay as they are.
fn to_srgb(image: DynamicImage, profile: &[u8]) -> DynamicImage {
    let Ok(profile) = ColorProfile::new_from_slice(profile) else { return image };
    let has_alpha = image.color().has_alpha();
    let layout = if has_alpha { Layout::Rgba } else { Layout::Rgb };
    let convert = profile.create_transform_8bit(layout, &ColorProfile::new_srgb(), layout, TransformOptions::default());
    let Ok(convert) = convert else { return image };
    let mut pixels = if has_alpha { DynamicImage::from(image.into_rgba8()) } else { image.into_rgb8().into() };
    let mut converted = vec![0; pixels.as_bytes().len()];
    if convert.transform(pixels.as_bytes(), &mut converted).is_ok() {
        match &mut pixels {
            DynamicImage::ImageRgba8(pixels) => pixels.copy_from_slice(&converted),
            DynamicImage::ImageRgb8(pixels) => pixels.copy_from_slice(&converted),
            _ => {}
        }
    }
    pixels
}

/// Put the image into the middle of its canvas, and in front of the background if there is one.
/// The result has eight bits for each colour, and transparency only if it needs that.
fn finish(image: DynamicImage, canvas: (u32, u32), background: Option<[u8; 3]>, format: ImageFormat) -> DynamicImage {
    let background = background.or((format == ImageFormat::Jpeg).then_some([255; 3]));
    let is_padded = image.dimensions() != canvas;
    if !is_padded && !image.color().has_alpha() {
        return image.into_rgb8().into();
    }
    let mut image = image.into_rgba8();
    if background.is_some() || is_padded {
        let behind = background.map_or(Rgba([0; 4]), |[red, green, blue]| Rgba([red, green, blue, 255]));
        let mut all = RgbaImage::from_pixel(canvas.0, canvas.1, behind);
        let (x, y) = ((canvas.0 - image.width()) / 2, (canvas.1 - image.height()) / 2);
        imageops::overlay(&mut all, &image, x.into(), y.into());
        image = all;
    }
    // In front of a background, some pixels are only almost opaque due to rounding.
    let is_opaque = background.is_some() || image.pixels().all(|pixel| pixel[3] == 255);
    let image = DynamicImage::from(image);
    if is_opaque { image.into_rgb8().into() } else { image }
}

fn write(image: &DynamicImage, format: ImageFormat, quality: u8) -> Result<Vec<u8>> {
    let (pixels, width, height) = (image.as_bytes(), image.width(), image.height());
    let mut content = Vec::new();
    match format {
        ImageFormat::Jpeg => {
            let sides = u16::try_from(width).and_then(|width| Ok((width, u16::try_from(height)?)));
            let (width, height) = sides.map_err(|_| failed("a JPEG can't be that large"))?;
            let mut encoder = jpeg_encoder::Encoder::new(&mut content, quality);
            encoder.set_optimized_huffman_tables(true);
            let colours = if image.color().has_alpha() { jpeg_encoder::ColorType::Rgba } else { jpeg_encoder::ColorType::Rgb };
            encoder.encode(pixels, width, height, colours).map_err(failed)?;
        }
        ImageFormat::Png => {
            let encoder = PngEncoder::new_with_quality(&mut content, png::CompressionType::Default, png::FilterType::Adaptive);
            encoder.write_image(pixels, width, height, image.color().into()).map_err(failed)?;
        }
        ImageFormat::Webp => {
            const LONGEST: u32 = 16_383;
            if width.max(height) > LONGEST {
                return Err(failed("a WebP can't be that large"));
            }
            let encoder = if image.color().has_alpha() {
                webp::Encoder::from_rgba(pixels, width, height)
            } else {
                webp::Encoder::from_rgb(pixels, width, height)
            };
            let written = encoder.encode_simple(false, quality.into());
            content = written.map_err(|e| failed(format!("{e:?}")))?.to_vec();
        }
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    const RED: [u8; 3] = [255, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 255];

    /// 40 x 20 pixels: the left half is red, the right one blue.
    fn flag() -> DynamicImage {
        RgbImage::from_fn(40, 20, |x, _| Rgb(if x < 20 { RED } else { BLUE })).into()
    }

    fn write_as(image: &DynamicImage, format: image::ImageFormat) -> Vec<u8> {
        let mut content = Cursor::new(Vec::new());
        image.write_to(&mut content, format).unwrap();
        content.into_inner()
    }

    fn png(image: &DynamicImage) -> Vec<u8> {
        write_as(image, image::ImageFormat::Png)
    }

    fn make(content: &[u8], content_type: &str, variation: Variation) -> (DynamicImage, ImageFormat) {
        let made = transform(content, content_type, &variation, 1_000_000).unwrap();
        let format = image::ImageFormat::from_mime_type(made.format.content_type()).unwrap();
        let image = image::load_from_memory_with_format(&made.content, format).unwrap();
        assert_eq!(image.dimensions(), (made.width, made.height));
        (image, made.format)
    }

    /// Whether this is about the colour, since the formats aren't exact.
    fn is(image: &DynamicImage, x: u32, y: u32, colour: [u8; 3]) -> bool {
        let pixel = image.get_pixel(x, y);
        pixel[3] == 255 && colour.iter().zip(pixel.0).all(|(expected, found)| expected.abs_diff(found) < 12)
    }

    #[test]
    fn every_size() {
        let content = png(&flag());
        let of = |variation| make(&content, "image/png", variation).0;
        let new = Variation::new;

        let small = of(new().resize_to_limit(20, 20));
        assert_eq!(small.dimensions(), (20, 10));
        assert!(is(&small, 2, 5, RED) && is(&small, 17, 5, BLUE));
        assert_eq!(of(new().resize_to_limit(100, 100)).dimensions(), (40, 20));
        assert_eq!(of(new().resize_to_fit(100, 100)).dimensions(), (100, 50));

        let square = of(new().resize_to_fill(10, 10));
        assert_eq!(square.dimensions(), (10, 10));
        assert!(is(&square, 1, 5, RED) && is(&square, 8, 5, BLUE));

        let padded = of(new().resize_and_pad(40, 40));
        assert!(padded.get_pixel(5, 5)[3] == 0 && is(&padded, 5, 20, RED));
        let padded = of(new().resize_and_pad(40, 40).background([0, 255, 0]));
        assert!(is(&padded, 5, 5, [0, 255, 0]) && is(&padded, 35, 20, BLUE) && !padded.color().has_alpha());

        let part = of(new().crop(20, 0, 20, 20).rotate(90).resize_to_limit(10, 10));
        assert!(part.dimensions() == (10, 10) && is(&part, 5, 5, BLUE));
        let turned = of(new().rotate(90));
        assert!(turned.dimensions() == (20, 40) && is(&turned, 10, 5, RED) && is(&turned, 10, 35, BLUE));
        let turned = of(new().rotate(180).grayscale());
        assert!(is(&turned, 35, 10, [54; 3]) && is(&turned, 5, 10, [18; 3]), "{:?}", turned.get_pixel(35, 10));
    }

    #[test]
    fn every_format() {
        let new = Variation::new();
        for (from, format, to) in [
            ("image/jpeg", image::ImageFormat::Jpeg, ImageFormat::Jpeg),
            ("image/png", image::ImageFormat::Png, ImageFormat::Png),
            ("image/webp", image::ImageFormat::WebP, ImageFormat::Webp),
            ("image/bmp", image::ImageFormat::Bmp, ImageFormat::Png),
            ("image/tiff", image::ImageFormat::Tiff, ImageFormat::Png),
        ] {
            let (image, made) = make(&write_as(&flag(), format), from, new);
            assert!(made == to && is(&image, 5, 10, RED) && is(&image, 35, 10, BLUE), "{from}");
        }
        // The library has no simple way to write these.
        let transparent = DynamicImage::from(flag().into_rgba8());
        for (from, format) in [("image/gif", image::ImageFormat::Gif), ("image/x-icon", image::ImageFormat::Ico)] {
            let (image, made) = make(&write_as(&transparent, format), from, new);
            assert!(made == ImageFormat::Png && is(&image, 5, 10, RED) && is(&image, 35, 10, BLUE), "{from}");
        }
        for format in [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::Webp] {
            let (image, made) = make(&png(&flag()), "image/png", new.format(format).quality(95));
            assert!(made == format && is(&image, 5, 10, RED) && is(&image, 35, 10, BLUE), "{format:?}");
        }
        let size =
            |quality| transform(&png(&flag()), "image/png", &new.format(ImageFormat::Jpeg).quality(quality), 1000).unwrap().content.len();
        assert!(size(10) < size(100));
    }

    #[test]
    fn transparency() {
        // Red, but only half of it is there.
        let glass = DynamicImage::from(RgbaImage::from_fn(20, 20, |x, _| Rgba([255, 0, 0, if x < 10 { 0 } else { 255 }])));
        let of = |variation| make(&png(&glass), "image/png", variation).0;
        for format in [ImageFormat::Png, ImageFormat::Webp] {
            let kept = of(Variation::new().format(format).resize_to_limit(10, 10));
            assert!(kept.get_pixel(1, 5)[3] < 10 && is(&kept, 8, 5, RED), "{format:?}");
        }
        let jpeg = of(Variation::new().format(ImageFormat::Jpeg));
        assert!(is(&jpeg, 1, 5, [255; 3]) && is(&jpeg, 18, 5, RED));
        let on_blue = of(Variation::new().background(BLUE));
        assert!(is(&on_blue, 1, 5, BLUE) && is(&on_blue, 18, 5, RED));
        let mist = DynamicImage::from(RgbaImage::from_fn(256, 8, |x, _| Rgba([0, 0, 0, x as u8])));
        for format in [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::Webp] {
            let (image, _) = make(&png(&mist), "image/png", Variation::new().format(format).background([255; 3]));
            assert!((0..256).step_by(15).all(|x| is(&image, x, 4, [255 - x as u8; 3])) && !image.color().has_alpha(), "{format:?}");
        }
        // The colour of what can't be seen doesn't matter.
        let edge =
            DynamicImage::from(RgbaImage::from_fn(20, 20, |x, _| if x < 10 { Rgba([0, 0, 0, 0]) } else { Rgba([255, 255, 255, 255]) }));
        let small = make(&png(&edge), "image/png", Variation::new().resize_to_fit(5, 5).background([255; 3])).0;
        assert!((0..5).all(|x| is(&small, x, 2, [255; 3])), "{:?}", small.as_bytes());
    }

    #[test]
    fn photos() {
        // The camera lay on its side, so the photo has to be turned clockwise.
        let exif = b"\xff\xe1\0\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let jpeg = write_as(&flag(), image::ImageFormat::Jpeg);
        let photo = [&jpeg[..2], exif, &jpeg[2..]].concat();
        let (upright, _) = make(&photo, "image/jpeg", Variation::new().resize_to_limit(10, 100));
        assert!(upright.dimensions() == (10, 20) && is(&upright, 5, 2, RED) && is(&upright, 5, 17, BLUE));

        // The same numbers mean stronger colours for the display of a phone.
        let orange = DynamicImage::from(RgbImage::from_pixel(8, 8, Rgb([200, 120, 60])));
        let mut content = Vec::new();
        let mut encoder = PngEncoder::new(&mut content);
        encoder.set_icc_profile(ColorProfile::new_display_p3().encode().unwrap()).unwrap();
        encoder.write_image(orange.as_bytes(), 8, 8, orange.color().into()).unwrap();
        let converted = make(&content, "image/png", Variation::new()).0.get_pixel(4, 4).0;
        assert!([213u8, 115, 42].iter().zip(converted).all(|(expected, found)| expected.abs_diff(found) < 3), "{converted:?}");
        let broken = to_srgb(orange.clone(), b"nonsense");
        assert_eq!(broken, orange);
    }

    #[test]
    fn what_can_not_be_done() {
        let content = png(&flag());
        let problem = |content: &[u8], content_type: &str, variation: Variation, pixels: u64| match transform(
            content,
            content_type,
            &variation,
            pixels,
        ) {
            Err(Error::Status(422, message)) => message,
            Err(e) => panic!("{e}"),
            Ok(_) => String::new(),
        };
        let new = Variation::new();
        assert_eq!(problem(&content, "image/png", new, 799), "the image can't be used: 40 x 20 pixels are too many");
        assert_eq!(problem(&content, "image/png", new, 800), "");
        let huge = new.resize_to_fit(1_000_000, 1_000_000);
        assert_eq!(
            problem(&content, "image/png", huge, 1000),
            "the image can't be used: a variant of 1000000 x 500000 pixels is too large"
        );
        for (content, content_type) in [(&content[..content.len() / 2], "image/png"), (b"nothing", "image/jpeg"), (&content, "image/gif")] {
            assert!(problem(content, content_type, new, 1000).starts_with("the image can't be used: "), "{content_type}");
        }
        assert_eq!(problem(&content, "image/svg+xml", new, 1000), "the image can't be used: nobody knows image/svg+xml");
        let ribbon = png(&RgbImage::new(20_000, 1).into());
        assert_eq!(
            problem(&ribbon, "image/png", new.format(ImageFormat::Webp), 20_000),
            "the image can't be used: a WebP can't be that large"
        );
    }
}
