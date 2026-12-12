use std::{
    io::{Cursor, Read},
    path::Path,
};

use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
};
use schema::unique_bytes::UniqueBytes;

pub const MAX_ICON_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ICON_DIMENSION: u32 = 8192;
pub const MAX_ICON_PIXELS: u64 = 16 * 1024 * 1024;
pub const MAX_ICON_SIZE: u32 = 256;
const MAX_ANIMATION_FRAMES: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconFormat {
    Raster(ImageFormat),
    Svg,
}

pub fn detect_format(bytes: &[u8]) -> Result<IconFormat, String> {
    if bytes.len() > MAX_ICON_BYTES {
        return Err(format!("Icon file exceeds the {} MiB limit", MAX_ICON_BYTES / 1024 / 1024));
    }

    if looks_like_svg(bytes) {
        return Ok(IconFormat::Svg);
    }

    let format = image::guess_format(bytes).map_err(|_| "Unrecognized image format".to_string())?;
    if !matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::WebP
            | ImageFormat::Gif
            | ImageFormat::Bmp
            | ImageFormat::Ico
            | ImageFormat::Tiff
            | ImageFormat::Avif
    ) {
        return Err(format!("Unsupported icon format: {format:?}"));
    }

    Ok(IconFormat::Raster(format))
}

pub fn process_icon(bytes: &[u8]) -> Result<UniqueBytes, String> {
    match detect_format(bytes)? {
        IconFormat::Svg => render_svg(bytes),
        IconFormat::Raster(ImageFormat::Avif) => {
            Err("AVIF icons are recognized but cannot be decoded by this build".to_string())
        },
        IconFormat::Raster(ImageFormat::Gif) => {
            validate_gif(bytes)?;
            Ok(UniqueBytes::from(bytes.to_vec()))
        },
        IconFormat::Raster(ImageFormat::WebP) => {
            let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(|err| format!("Invalid WebP icon: {err}"))?;
            let (width, height) = decoder.dimensions();
            validate_dimensions(width, height)?;
            if decoder.has_animation() {
                validate_webp_animation(bytes)?;
                Ok(UniqueBytes::from(bytes.to_vec()))
            } else {
                rasterize_static(bytes, ImageFormat::WebP)
            }
        },
        IconFormat::Raster(format) => rasterize_static(bytes, format),
    }
}

pub fn process_icon_file(path: &Path) -> Result<UniqueBytes, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("Unable to read image icon: {error}"))?;
    let mut bytes = Vec::new();
    file.take((MAX_ICON_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Unable to read image icon: {error}"))?;
    process_icon(&bytes)
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    text.find("<svg").is_some_and(|index| index < 4096)
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), String> {
    if width == 0
        || height == 0
        || width > MAX_ICON_DIMENSION
        || height > MAX_ICON_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_ICON_PIXELS
    {
        return Err(format!("Icon dimensions ({width}x{height}) exceed the supported limit"));
    }
    Ok(())
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_ICON_DIMENSION);
    limits.max_image_height = Some(MAX_ICON_DIMENSION);
    limits.max_alloc = Some(MAX_ICON_PIXELS * 4);
    limits
}

fn rasterize_static(bytes: &[u8], format: ImageFormat) -> Result<UniqueBytes, String> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits());
    let mut decoder = reader.into_decoder().map_err(|err| format!("Unable to read image icon: {err}"))?;
    let orientation = decoder.orientation().map_err(|err| format!("Unable to read image orientation: {err}"))?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|err| format!("Unable to decode image icon: {err}"))?;
    image.apply_orientation(orientation);
    validate_dimensions(image.width(), image.height())?;
    let image = if image.width() > MAX_ICON_SIZE || image.height() > MAX_ICON_SIZE {
        image.thumbnail(MAX_ICON_SIZE, MAX_ICON_SIZE)
    } else {
        image
    };

    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|err| format!("Unable to prepare image icon: {err}"))?;
    Ok(UniqueBytes::from(output.into_inner()))
}

fn validate_gif(bytes: &[u8]) -> Result<(), String> {
    let decoder = GifDecoder::new(Cursor::new(bytes)).map_err(|err| format!("Invalid GIF icon: {err}"))?;
    let (width, height) = decoder.dimensions();
    validate_dimensions(width, height)?;
    let mut decoder = decoder;
    decoder
        .set_limits(limits())
        .map_err(|err| format!("GIF dimensions exceed the supported limit: {err}"))?;

    let mut count = 0;
    for frame in decoder.into_frames() {
        frame.map_err(|err| format!("Unable to decode GIF frame: {err}"))?;
        count += 1;
        if count > MAX_ANIMATION_FRAMES {
            return Err(format!("Animated icons may contain at most {MAX_ANIMATION_FRAMES} frames"));
        }
    }
    if count == 0 {
        return Err("GIF icon contains no frames".to_string());
    }
    Ok(())
}

fn validate_webp_animation(bytes: &[u8]) -> Result<(), String> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(|err| format!("Invalid WebP icon: {err}"))?;
    decoder
        .set_limits(limits())
        .map_err(|err| format!("WebP dimensions exceed the supported limit: {err}"))?;
    let mut count = 0;
    for frame in decoder.into_frames() {
        frame.map_err(|err| format!("Unable to decode WebP frame: {err}"))?;
        count += 1;
        if count > MAX_ANIMATION_FRAMES {
            return Err(format!("Animated icons may contain at most {MAX_ANIMATION_FRAMES} frames"));
        }
    }
    if count == 0 {
        return Err("WebP icon contains no frames".to_string());
    }
    Ok(())
}

fn render_svg(bytes: &[u8]) -> Result<UniqueBytes, String> {
    let options = resvg::usvg::Options {
        // Keep user-provided SVGs self-contained and prevent external resource loading.
        image_href_resolver: resvg::usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = resvg::usvg::Tree::from_data(bytes, &options).map_err(|err| format!("Invalid SVG icon: {err}"))?;
    let size = tree.size();
    let width = size.width();
    let height = size.height();
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || width > MAX_ICON_DIMENSION as f32
        || height > MAX_ICON_DIMENSION as f32
        || f64::from(width) * f64::from(height) > MAX_ICON_PIXELS as f64
    {
        return Err("SVG icon dimensions exceed the supported limit".to_string());
    }

    let scale = MAX_ICON_SIZE as f32 / width.max(height);
    let output_width = (width * scale).ceil().max(1.0) as u32;
    let output_height = (height * scale).ceil().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(output_width, output_height)
        .ok_or_else(|| "Unable to allocate SVG icon image".to_string())?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let png = pixmap.encode_png().map_err(|err| format!("Unable to rasterize SVG icon: {err}"))?;
    Ok(UniqueBytes::from(png))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{
        Delay, ExtendedColorType, Frame, GenericImageView, ImageBuffer, Rgba,
        codecs::{gif::GifEncoder, webp::WebPEncoder},
    };

    #[test]
    fn detects_supported_formats_from_file_contents() {
        let samples: &[(&[u8], IconFormat)] = &[
            (b"\x89PNG\r\n\x1a\n", IconFormat::Raster(ImageFormat::Png)),
            (b"\xff\xd8\xff", IconFormat::Raster(ImageFormat::Jpeg)),
            (b"RIFF\x00\x00\x00\x00WEBP", IconFormat::Raster(ImageFormat::WebP)),
            (b"GIF89a", IconFormat::Raster(ImageFormat::Gif)),
            (b"BM", IconFormat::Raster(ImageFormat::Bmp)),
            (b"\x00\x00\x01\x00", IconFormat::Raster(ImageFormat::Ico)),
            (b"II*\x00", IconFormat::Raster(ImageFormat::Tiff)),
            (b"\x00\x00\x00\x18ftypavif", IconFormat::Raster(ImageFormat::Avif)),
            (b"<?xml version=\"1.0\"?><svg/>", IconFormat::Svg),
        ];

        for (contents, expected) in samples {
            assert_eq!(detect_format(contents).unwrap(), *expected);
        }
    }

    #[test]
    fn normalizes_static_images_to_small_png_preserving_alpha_and_aspect_ratio() {
        let mut bytes = Vec::new();
        DynamicImage::ImageRgba8(ImageBuffer::from_pixel(600, 300, Rgba([255, 0, 0, 128])))
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();

        let processed = process_icon(&bytes).unwrap();
        assert_eq!(image::guess_format(&processed).unwrap(), ImageFormat::Png);
        let decoded = image::load_from_memory(&processed).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (256, 128));
        assert_eq!(decoded.get_pixel(10, 10).0, [255, 0, 0, 128]);
    }

    #[test]
    fn applies_jpeg_exif_orientation_before_resizing() {
        let mut jpeg = Vec::new();
        DynamicImage::ImageRgb8(ImageBuffer::from_pixel(8, 4, image::Rgb([20, 40, 60])))
            .write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg)
            .unwrap();

        let exif_payload = [
            b'E', b'x', b'i', b'f', 0, 0, b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0,
            0, 0, 0, 0, 0,
        ];
        let mut oriented_jpeg = jpeg[..2].to_vec();
        oriented_jpeg.extend_from_slice(&[0xff, 0xe1, 0, 34]);
        oriented_jpeg.extend_from_slice(&exif_payload);
        oriented_jpeg.extend_from_slice(&jpeg[2..]);

        let processed = process_icon(&oriented_jpeg).unwrap();
        let decoded = image::load_from_memory(&processed).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (4, 8));
    }

    #[test]
    fn rasterizes_bmp_webp_ico_and_tiff_images() {
        let rgba = ImageBuffer::from_pixel(12, 6, Rgba([40, 80, 120, 255]));
        let mut bmp = Vec::new();
        DynamicImage::ImageRgba8(rgba.clone())
            .write_to(&mut Cursor::new(&mut bmp), ImageFormat::Bmp)
            .unwrap();

        let mut webp = Vec::new();
        WebPEncoder::new_lossless(&mut webp)
            .encode(rgba.as_raw(), 12, 6, ExtendedColorType::Rgba8)
            .unwrap();

        let mut png = Vec::new();
        DynamicImage::ImageRgba8(rgba.clone())
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        let mut ico = vec![0, 0, 1, 0, 1, 0, 12, 6, 0, 0, 1, 0, 32, 0];
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(&png);

        let mut tiff = Vec::new();
        DynamicImage::ImageRgba8(rgba)
            .write_to(&mut Cursor::new(&mut tiff), ImageFormat::Tiff)
            .unwrap();

        for bytes in [&bmp, &webp, &ico, &tiff] {
            let processed = process_icon(bytes).unwrap();
            let decoded = image::load_from_memory(&processed).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (12, 6));
            assert_eq!(decoded.get_pixel(0, 0).0, [40, 80, 120, 255]);
        }
    }

    #[test]
    fn preserves_animated_gif_bytes_after_validation() {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            let frames = [
                Frame::from_parts(
                    ImageBuffer::from_pixel(8, 8, Rgba([255, 0, 0, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ),
                Frame::from_parts(
                    ImageBuffer::from_pixel(8, 8, Rgba([0, 255, 0, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ),
            ];
            encoder.encode_frames(frames).unwrap();
        }

        let processed = process_icon(&bytes).unwrap();
        assert_eq!(&*processed, bytes);
        assert_eq!(image::guess_format(&processed).unwrap(), ImageFormat::Gif);
    }

    #[test]
    fn rasterizes_svg_without_running_script_content() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><script>throw 1</script><rect width="20" height="10" fill="#ff0000"/></svg>"##;
        let processed = process_icon(svg).unwrap();
        assert_eq!(image::guess_format(&processed).unwrap(), ImageFormat::Png);
        let decoded = image::load_from_memory(&processed).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (256, 128));
    }

    #[test]
    fn rejects_oversized_and_unrecognized_inputs() {
        assert!(detect_format(&vec![0; MAX_ICON_BYTES + 1]).is_err());
        assert!(detect_format(b"not an image").is_err());
        assert!(process_icon(b"\x89PNG\r\n\x1a\n").is_err());
        assert!(process_icon(br#"<svg xmlns="http://www.w3.org/2000/svg" width="8193" height="1"/>"#).is_err());
    }

    #[test]
    fn reports_avif_decoder_unavailability() {
        let avif_signature = b"\x00\x00\x00\x18ftypavif";
        assert_eq!(
            process_icon(avif_signature).unwrap_err(),
            "AVIF icons are recognized but cannot be decoded by this build"
        );
    }
}
