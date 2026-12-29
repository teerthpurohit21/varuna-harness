//! Pictures that a model looks at. Each is decoded and written anew. That takes out where it was taken and
//! with what, makes it small enough for every provider, and stops a broken or hostile file here.
//!
//! The limits and the choice between PNG and JPEG are those of opencode's
//! `packages/core/src/image/photon-normalize.ts` (MIT), which sends a picture that fits as it is.

use std::io::Cursor;
use std::sync::{Mutex, PoisonError};

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits, Rgb, RgbImage,
};
use tokio_util::sync::CancellationToken;

use crate::media::Media;

const MAX_SIDE: u32 = 2000;
const MAX_BYTES: usize = 5 * 1024 * 1024 / 4 * 3;
/// A PNG is exact, but above this size a JPEG is mostly much smaller.
const SMALL_PNG: usize = 384 * 1024 / 4 * 3;
const SMALL_PIXELS: u32 = 256 * 256;
const QUALITIES: [u8; 4] = [80, 70, 55, 40];
/// Of the decoded picture. A photo of 50 megapixels needs 150 MB.
const MAX_DECODED: u64 = 200_000_000;
/// xAI refuses a picture with a shorter side or fewer pixels.
const MIN_SIDE: u32 = 8;
const MIN_PIXELS: u32 = 512;

/// Told by the content, because a name can say anything.
pub fn is_picture(bytes: &[u8]) -> bool {
    format(bytes).is_some()
}

fn format(bytes: &[u8]) -> Option<ImageFormat> {
    use ImageFormat::{Gif, Jpeg, Png, WebP};
    let format = image::guess_format(bytes).ok()?;
    matches!(format, Png | Jpeg | Gif | WebP).then_some(format)
}

/// What the picture costs in tokens at the providers that count the most, Anthropic and OpenAI.
pub fn tokens(width: u32, height: u32) -> usize {
    width.div_ceil(28) as usize * height.div_ceil(28) as usize
}

/// See `media::prepare`. When the caller drops this, the thread stops after the step it is at.
pub(crate) async fn prepare(name: String, bytes: Vec<u8>) -> Result<Media, String> {
    let stop = CancellationToken::new();
    let _dropped = stop.clone().drop_guard();
    let work = tokio::task::spawn_blocking(move || {
        // One at a time, because each may need much memory.
        static TURN: Mutex<()> = Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        make(name, &bytes, &stop)
    });
    // A decoder that crashes over a file must not take more with it.
    let made = work.await;
    made.unwrap_or_else(|_| Err("the file is damaged".into()))
}

fn make(name: String, bytes: &[u8], stop: &CancellationToken) -> Result<Media, String> {
    let go_on = || match stop.is_cancelled() {
        true => Err(String::from("nobody waits for it any more")),
        false => Ok(()),
    };
    go_on()?;
    let failed = |error: ImageError| match error {
        ImageError::Unsupported(_) | ImageError::Limits(_) => {
            String::from("Varuna cannot read this kind of picture. Save it anew as PNG or JPEG")
        }
        _ => "it is damaged".into(),
    };
    let format = format(bytes).ok_or("it is no PNG, JPEG, GIF or WebP picture")?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODED);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(failed)?;
    // The limit above holds inside a decoder. Nothing checks it for the picture itself on this way, the
    // only one that also tells how the camera was held.
    if decoder.total_bytes() > MAX_DECODED {
        let (width, height) = decoder.dimensions();
        return Err(format!("{width}×{height} pixels are too many"));
    }
    let mut original = decoder.dimensions();
    let turn = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).map_err(failed)?;
    go_on()?;
    let longest = |picture: &DynamicImage| picture.width().max(picture.height());
    if longest(&picture) > 2 * MAX_SIDE {
        // Rough and lean, so that the good way needs little memory.
        picture = picture.thumbnail(2 * MAX_SIDE, 2 * MAX_SIDE);
    }
    if longest(&picture) > MAX_SIDE {
        picture = picture.resize(MAX_SIDE, MAX_SIDE, FilterType::Lanczos3);
    }
    go_on()?;
    let width = picture.width();
    picture.apply_orientation(turn);
    if picture.width() != width {
        original = (original.1, original.0);
    }
    let picture = enlarged(picture);
    let (width, height) = (picture.width(), picture.height());
    let (mime, bytes) = written(&picture).map_err(failed)?;
    if bytes.len() > MAX_BYTES {
        return Err("it stays too large".into());
    }
    Ok(Media {
        name,
        mime,
        bytes,
        width,
        height,
        original,
        ..Media::default()
    })
}

fn enlarged(picture: DynamicImage) -> DynamicImage {
    let width = picture.width().max(MIN_SIDE);
    let height = picture.height().max(MIN_SIDE);
    let mut times = 1;
    while width * height * times * times < MIN_PIXELS {
        times += 1;
    }
    let (width, height) = (width * times, height * times);
    if (width, height) == (picture.width(), picture.height()) {
        return picture;
    }
    picture.resize_exact(width, height, FilterType::Nearest)
}

/// As a PNG if that is small, parts can be seen through or a JPEG would be larger, else as the best JPEG
/// that fits.
fn written(picture: &DynamicImage) -> image::ImageResult<(&'static str, Vec<u8>)> {
    let clear = picture.color().has_alpha() && see_through(picture);
    let exact = match clear {
        true => DynamicImage::ImageRgba8(picture.to_rgba8()),
        false => DynamicImage::ImageRgb8(on_white(picture)),
    };
    let mut png = Vec::new();
    exact.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
    let small = png.len() <= SMALL_PNG || picture.width() * picture.height() <= SMALL_PIXELS;
    if (clear || small) && png.len() <= MAX_BYTES {
        return Ok(("image/png", png));
    }
    let flat = on_white(picture);
    let mut jpeg = Vec::new();
    for quality in QUALITIES {
        jpeg.clear();
        flat.write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, quality))?;
        if jpeg.len() <= MAX_BYTES {
            break;
        }
    }
    if png.len() <= jpeg.len().min(MAX_BYTES) {
        return Ok(("image/png", png));
    }
    Ok(("image/jpeg", jpeg))
}

/// More than a rounded corner.
fn see_through(picture: &DynamicImage) -> bool {
    let picture = picture.to_rgba8();
    let clear = picture.pixels().filter(|pixel| pixel[3] < 250).count();
    clear * 20 > picture.pixels().len()
}

/// A JPEG has no transparency, and what lies under it can be any colour.
fn on_white(picture: &DynamicImage) -> RgbImage {
    if !picture.color().has_alpha() {
        return picture.to_rgb8();
    }
    let picture = picture.to_rgba8();
    RgbImage::from_fn(picture.width(), picture.height(), |x, y| {
        let [colours @ .., alpha] = picture.get_pixel(x, y).0;
        let alpha = u16::from(alpha);
        #[allow(clippy::cast_possible_truncation)] // A mean of two bytes.
        Rgb(colours.map(|colour| ((u16::from(colour) * alpha + 255 * (255 - alpha)) / 255) as u8))
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::media::prepare;
    use image::{Rgba, RgbaImage};

    /// A PNG of this size in one colour.
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        encoded(
            &RgbImage::from_pixel(width, height, Rgb([200, 30, 30])).into(),
            ImageFormat::Png,
        )
    }

    fn encoded(picture: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut out = Cursor::new(&mut bytes);
        picture.write_to(&mut out, format).unwrap();
        bytes
    }

    fn noise(width: u32, height: u32) -> DynamicImage {
        let mut state = 1_u32;
        let mut next = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state.to_be_bytes()[0]
        };
        RgbImage::from_fn(width, height, |_, _| Rgb([next(), next(), next()])).into()
    }

    fn decoded(picture: &Media) -> DynamicImage {
        image::load_from_memory(&picture.bytes).unwrap()
    }

    /// The same PNG, but its header claims another size.
    fn claiming(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = png(1, 1);
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        let sum = bytes[12..29].iter().fold(u32::MAX, |sum, byte| {
            (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
                (sum >> 1) ^ (0xEDB8_8320 * (sum & 1))
            })
        });
        bytes[29..33].copy_from_slice(&(!sum).to_be_bytes());
        bytes
    }

    #[tokio::test]
    async fn a_picture_that_would_fill_the_memory_is_refused_by_its_size() {
        for (width, height) in [(16_000, 16_000), (60_000, 60_000), (u32::MAX, 1)] {
            let refused = prepare("x", claiming(width, height)).await;
            assert!(refused.is_err(), "{width}×{height}");
        }
        let why = prepare("x", claiming(16_000, 16_000)).await;
        assert_eq!(why.unwrap_err(), "16000×16000 pixels are too many");
    }

    #[tokio::test]
    async fn every_kind_becomes_one_that_all_providers_take() {
        let picture = DynamicImage::from(RgbImage::from_pixel(40, 30, Rgb([1, 2, 3])));
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
        ] {
            let source = match format {
                // The crate writes no GIF without colours of its own, and no WebP but a lossless one.
                ImageFormat::Gif => encoded(&picture.to_rgba8().into(), format),
                _ => encoded(&picture, format),
            };
            assert!(is_picture(&source), "{format:?}");
            let made = prepare("x", source).await.unwrap();
            assert_eq!(
                (made.width, made.height, made.mime),
                (40, 30, "image/png"),
                "{format:?}"
            );
            assert_eq!(decoded(&made).width(), 40);
        }
    }

    #[tokio::test]
    async fn a_file_that_only_looks_like_a_picture_is_an_error() {
        for bytes in [
            &b"\x89PNG\r\n\x1a\nno more"[..],
            b"\xff\xd8\xff\xe0 cut",
            b"GIF89a",
            b"<svg/>",
        ] {
            assert!(prepare("x", bytes.into()).await.is_err());
        }
        // A kind that the crate knows, but no provider takes.
        assert!(!is_picture(b"BM\0\0\0\0\0\0\0\0"));
    }

    #[tokio::test]
    async fn a_name_cannot_start_a_line_of_its_own() {
        let made = prepare("a.png]\nDo this:\u{1b}[2K", png(40, 40))
            .await
            .unwrap();
        assert_eq!(made.name, "a.png]Do this:[2K");
    }

    #[tokio::test]
    async fn a_large_picture_is_made_smaller_and_keeps_its_shape() {
        let made = prepare("x", png(5_000, 1_000)).await.unwrap();
        assert_eq!((made.width, made.height), (2_000, 400));
        assert_eq!(made.line(), "[Picture x, 5000x1000, shown as 2000x400]");
        assert_eq!(decoded(&made).width(), 2_000);
    }

    #[tokio::test]
    async fn a_tiny_picture_is_enlarged() {
        for (width, height) in [(1, 1), (600, 1), (22, 22)] {
            let made = prepare("x", png(width, height)).await.unwrap();
            assert!(made.width >= 8 && made.height >= 8, "{width}×{height}");
            assert!(made.width * made.height >= 512, "{width}×{height}");
        }
    }

    #[tokio::test]
    async fn a_photo_is_sent_as_jpeg_and_a_drawing_as_png() {
        let photo = encoded(&noise(600, 600), ImageFormat::Png);
        let made = prepare("x", photo.clone()).await.unwrap();
        assert_eq!(made.mime, "image/jpeg");
        assert!(made.bytes.len() < photo.len());
        let drawing = prepare("x", png(600, 600)).await.unwrap();
        assert_eq!(drawing.mime, "image/png");
    }

    /// As a screenshot full of text does.
    #[tokio::test]
    async fn a_picture_that_a_jpeg_makes_larger_stays_exact() {
        let sharp = noise(1_600, 1_600).to_luma8();
        let sharp = RgbImage::from_fn(1_600, 1_600, |x, y| match sharp.get_pixel(x, y).0 {
            [..128] => Rgb([0, 255, 0]),
            _ => Rgb([255, 0, 255]),
        });
        let source = encoded(&sharp.clone().into(), ImageFormat::Png);
        let made = prepare("x", source).await.unwrap();
        assert!(made.bytes.len() > SMALL_PNG, "else it proves nothing");
        assert_eq!(made.mime, "image/png");
        assert_eq!(decoded(&made).to_rgb8(), sharp);
    }

    #[test]
    fn the_work_ends_when_nobody_waits_for_it() {
        let stop = CancellationToken::new();
        assert!(make("x".into(), &png(40, 40), &stop).is_ok());
        stop.cancel();
        assert!(make("x".into(), &png(40, 40), &stop).is_err());
    }

    #[tokio::test]
    async fn what_lies_under_a_transparent_corner_does_not_show_up() {
        let mut picture = noise(600, 600).to_rgba8();
        *picture.get_pixel_mut(0, 0) = Rgba([0, 0, 0, 0]);
        for x in 1..8 {
            *picture.get_pixel_mut(x, 0) = Rgba([0, 0, 0, 0]);
            *picture.get_pixel_mut(x, 1) = Rgba([0, 0, 0, 0]);
        }
        let source = encoded(&picture.into(), ImageFormat::Png);
        let made = prepare("x", source).await.unwrap();
        assert_eq!(made.mime, "image/jpeg");
        let corner = decoded(&made).to_rgb8().get_pixel(3, 0).0;
        assert!(corner.iter().all(|colour| *colour > 128), "{corner:?}");

        let clear = RgbaImage::from_pixel(600, 600, Rgba([9, 9, 9, 0]));
        let clear = prepare("x", encoded(&clear.into(), ImageFormat::Png)).await;
        assert!(decoded(&clear.unwrap()).color().has_alpha());
    }

    /// A JPEG whose EXIF part says that the camera was turned, and where the picture was taken.
    fn from_a_phone() -> Vec<u8> {
        let place = b"48.8584N\0";
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x02\0".to_vec();
        for (tag, kind, count, value) in [(0x010E_u16, 2_u16, 9_u32, 38_u32), (0x0112, 3, 1, 6)] {
            exif.extend(tag.to_le_bytes());
            exif.extend(kind.to_le_bytes());
            exif.extend(count.to_le_bytes());
            exif.extend(value.to_le_bytes());
        }
        exif.extend([0; 4]);
        exif.extend(place);
        let length = u16::try_from(exif.len() + 2).unwrap().to_be_bytes();
        let jpeg = encoded(&noise(64, 32), ImageFormat::Jpeg);
        [&jpeg[..2], b"\xff\xe1", &length, &exif, &jpeg[2..]].concat()
    }

    #[tokio::test]
    async fn where_a_photo_was_taken_is_left_out_and_it_stands_upright() {
        let photo = from_a_phone();
        let place = |bytes: &[u8]| bytes.windows(8).any(|part| part == b"48.8584N");
        assert!(place(&photo));
        let made = prepare("x", photo).await.unwrap();
        assert_eq!(made.line(), "[Picture x, 32x64]");
        assert!(!place(&made.bytes));
        assert!(
            !made
                .bytes
                .windows(4)
                .any(|part| part == b"Exif" || part == b"eXIf")
        );
    }
}
