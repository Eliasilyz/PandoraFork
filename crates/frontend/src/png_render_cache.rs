use std::{
    io::Cursor,
    rc::Rc,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use atomic_time::AtomicInstant;
use gpui::{App, RenderImage};
use image::{
    AnimationDecoder, DynamicImage, Frame, ImageDecoder, ImageFormat, ImageReader, Limits,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
    imageops::FilterType,
};
use intrusive_collections::{LinkedList, LinkedListLink, intrusive_adapter};
use rustc_hash::{FxHashMap, FxHashSet};
use schema::unique_bytes::UniqueBytes;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub enum ImageTransformation {
    None,
    Resize {
        width: u32,
        height: u32,
    },
    ResizeToWidth {
        width: u32,
    },
    CropAndScale {
        min_x: u32,
        min_y: u32,
        width: u32,
        height: u32,
        scale: u32,
    }
}

type CacheKey = (UniqueBytes, ImageTransformation, bool);

struct CacheEntry {
    link: LinkedListLink,
    key: CacheKey,
    expiring: AtomicInstant,
    value: Option<Arc<RenderImage>>,
}

intrusive_adapter!(CacheEntryAdapter = Rc<CacheEntry>: CacheEntry { link: LinkedListLink });

#[derive(Default)]
struct PngRenderCache {
    map: FxHashMap<CacheKey, Rc<CacheEntry>>,
    in_flight: FxHashSet<CacheKey>,
    expiring: LinkedList<CacheEntryAdapter>,
    submitted_cleanup: bool,
}

impl gpui::Global for PngRenderCache {}

const EXPIRY_SECONDS: u64 = 60;
const MAX_CACHED_IMAGES: usize = 256;

pub fn render(image: UniqueBytes, cx: &mut App) -> gpui::Img {
    render_with_transform(image, ImageTransformation::None, cx)
}

pub fn render_with_transform(image: UniqueBytes, transform: ImageTransformation, cx: &mut App) -> gpui::Img {
    let animations_paused = crate::background::icons_should_pause(cx);
    let key: CacheKey = (image, transform, animations_paused);

    let (result, should_decode, should_cleanup) = {
        let cache = cx.default_global::<PngRenderCache>();
        if let Some(entry) = cache.map.get(&key).cloned() {
            entry.expiring.store(Instant::now() + Duration::from_secs(EXPIRY_SECONDS), Ordering::Relaxed);
            unsafe {
                cache.expiring.cursor_mut_from_ptr(Rc::as_ptr(&entry)).remove();
            }
            cache.expiring.push_back(entry.clone());

            let img = if let Some(render_image) = entry.value.clone() {
                gpui::img(render_image)
            } else {
                gpui::img(gpui::ImageSource::Resource(gpui::Resource::Embedded("images/missing.png".into())))
            };
            let cleanup = !cache.submitted_cleanup && cache.map.len() > MAX_CACHED_IMAGES;
            if cleanup {
                cache.submitted_cleanup = true;
            }
            (img, false, cleanup)
        } else {
            let start_decode = cache.in_flight.insert(key.clone());
            let img = gpui::img(gpui::ImageSource::Resource(gpui::Resource::Embedded("images/default_mod.png".into())));
            let cleanup = !cache.submitted_cleanup && cache.map.len() > MAX_CACHED_IMAGES;
            if cleanup {
                cache.submitted_cleanup = true;
            }
            (img, start_decode, cleanup)
        }
    };

    if should_decode {
        let decode_key = key.clone();
        cx.spawn(async move |cx| {
            let decode_bytes = decode_key.0.clone();
            let decode_transform = decode_key.1;
            let decode_paused = decode_key.2;
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    decode_render_image(&decode_bytes, decode_transform, decode_paused)
                })
                .await;

            let _ = cx.update_global(|cache: &mut PngRenderCache, cx| {
                cache.in_flight.remove(&decode_key);
                let render_image = match decoded {
                    Ok(frames) => Some(Arc::new(RenderImage::new(frames))),
                    Err(error) => {
                        log::warn!("Error loading instance icon image: {error}");
                        None
                    },
                };

                if !cache.map.contains_key(&decode_key) {
                    let entry = Rc::new(CacheEntry {
                        link: LinkedListLink::new(),
                        key: decode_key.clone(),
                        expiring: AtomicInstant::new(Instant::now() + Duration::from_secs(EXPIRY_SECONDS)),
                        value: render_image,
                    });
                    cache.map.insert(decode_key, entry.clone());
                    cache.expiring.push_back(entry);
                }

                evict_cache(cache, cx);
                cx.refresh_windows();
            });
        }).detach();
    }

    if should_cleanup {
        cx.spawn(async |cx| {
            let _ = cx.update_global(|cache: &mut PngRenderCache, cx| {
                evict_cache(cache, cx);
                cache.submitted_cleanup = false;
            });
        }).detach();
    }

    result
}

fn evict_cache(cache: &mut PngRenderCache, cx: &mut App) {
    let now = Instant::now();
    while cache.map.len() > MAX_CACHED_IMAGES {
        let Some(entry) = cache.expiring.pop_front() else {
            break;
        };
        cache.map.remove(&entry.key);
        if let Some(image) = &entry.value {
            cx.drop_image(image.clone(), None);
        }
    }

    let mut cursor = cache.expiring.front_mut();
    while let Some(entry) = cursor.get() {
        if now > entry.expiring.load(Ordering::Relaxed) {
            let entry = cursor.remove().expect("present");
            cache.map.remove(&entry.key);
            if let Some(image) = &entry.value {
                cx.drop_image(image.clone(), None);
            }
        } else {
            break;
        }
    }
}

const MAX_RENDER_BYTES: usize = 16 * 1024 * 1024;
const MAX_RENDER_DIMENSION: u32 = 8192;
const MAX_RENDER_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_RENDER_FRAMES: usize = 60;
const MAX_RENDER_ICON_SIZE: u32 = 256;

fn decode_render_image(
    bytes: &[u8],
    transform: ImageTransformation,
    animations_paused: bool,
) -> Result<Vec<Frame>, String> {
    if bytes.len() > MAX_RENDER_BYTES {
        return Err("Image file exceeds the 16 MiB limit".to_string());
    }

    let format = image::guess_format(bytes).map_err(|err| format!("Unknown image format: {err}"))?;
    let mut frames = match format {
        ImageFormat::Gif => {
            let decoder = GifDecoder::new(Cursor::new(bytes))
                .map_err(|err| format!("Invalid GIF image: {err}"))?;
            let (width, height) = decoder.dimensions();
            validate_render_dimensions(width, height)?;
            let mut decoder = decoder;
            decoder
                .set_limits(render_limits())
                .map_err(|err| format!("GIF dimensions exceed the supported limit: {err}"))?;
            collect_animation_frames(decoder.into_frames(), transform, animations_paused)?
        }
        ImageFormat::WebP => {
            let mut decoder = WebPDecoder::new(Cursor::new(bytes))
                .map_err(|err| format!("Invalid WebP image: {err}"))?;
            let (width, height) = decoder.dimensions();
            validate_render_dimensions(width, height)?;
            if decoder.has_animation() {
                let _ = decoder.set_background_color(image::Rgba([0, 0, 0, 0]));
                decoder
                    .set_limits(render_limits())
                    .map_err(|err| format!("WebP dimensions exceed the supported limit: {err}"))?;
                collect_animation_frames(decoder.into_frames(), transform, animations_paused)?
            } else {
                let image = decode_static_image(bytes, format)?;
                vec![make_static_frame(image, transform)]
            }
        }
        format => {
            let image = decode_static_image(bytes, format)?;
            vec![make_static_frame(image, transform)]
        }
    };

    if frames.is_empty() {
        return Err("Image contains no decodable frames".to_string());
    }

    for frame in &mut frames {
        for pixel in frame.buffer_mut().chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
    }
    Ok(frames)
}

fn collect_animation_frames(
    frames: impl Iterator<Item = image::ImageResult<Frame>>,
    transform: ImageTransformation,
    animations_paused: bool,
) -> Result<Vec<Frame>, String> {
    let mut output = Vec::new();
    for (index, frame) in frames.enumerate() {
        if index >= MAX_RENDER_FRAMES {
            return Err(format!(
                "Animated images may contain at most {MAX_RENDER_FRAMES} frames"
            ));
        }
        let frame = frame.map_err(|err| format!("Unable to decode animation frame: {err}"))?;
        let delay = Duration::from(frame.delay());
        let delay = if delay < Duration::from_millis(20) {
            image::Delay::from_numer_denom_ms(100, 1)
        } else if delay > Duration::from_secs(5) {
            image::Delay::from_numer_denom_ms(5000, 1)
        } else {
            frame.delay()
        };
        let image = DynamicImage::ImageRgba8(frame.into_buffer());
        let frame = Frame::from_parts(render_sized_image(image, transform).into_rgba8(), 0, 0, delay);
        if !animations_paused || output.is_empty() {
            output.push(frame);
        }
        if animations_paused {
            break;
        }
    }
    Ok(output)
}

fn decode_static_image(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(render_limits());
    let mut decoder = reader
        .into_decoder()
        .map_err(|err| format!("Unable to read image: {err}"))?;
    let orientation = decoder
        .orientation()
        .map_err(|err| format!("Unable to read image orientation: {err}"))?;
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|err| format!("Unable to decode image: {err}"))?;
    image.apply_orientation(orientation);
    validate_render_dimensions(image.width(), image.height())?;
    Ok(image)
}

fn render_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_RENDER_DIMENSION);
    limits.max_image_height = Some(MAX_RENDER_DIMENSION);
    limits.max_alloc = Some(MAX_RENDER_PIXELS * 4);
    limits
}

fn validate_render_dimensions(width: u32, height: u32) -> Result<(), String> {
    if width == 0
        || height == 0
        || width > MAX_RENDER_DIMENSION
        || height > MAX_RENDER_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_RENDER_PIXELS
    {
        return Err(format!("Image dimensions ({width}x{height}) exceed the supported limit"));
    }
    Ok(())
}

fn make_static_frame(image: DynamicImage, transform: ImageTransformation) -> Frame {
    Frame::new(render_sized_image(image, transform).into_rgba8())
}

fn render_sized_image(image: DynamicImage, transform: ImageTransformation) -> DynamicImage {
    let image = transform_image(image, transform);
    if image.width() > MAX_RENDER_ICON_SIZE || image.height() > MAX_RENDER_ICON_SIZE {
        image.thumbnail(MAX_RENDER_ICON_SIZE, MAX_RENDER_ICON_SIZE)
    } else {
        image
    }
}

fn transform_image(mut image: DynamicImage, transform: ImageTransformation) -> DynamicImage {
    match transform {
        ImageTransformation::None => {}
        ImageTransformation::Resize { width, height } => {
            if image.width() != width || image.height() != height {
                let filter = if image.width() > width || image.height() > height {
                    FilterType::Lanczos3
                } else {
                    FilterType::Nearest
                };
                image = image.resize(width, height, filter);
            }
        }
        ImageTransformation::ResizeToWidth { width } => {
            let height = ((image.height() as f64 * width as f64 / image.width() as f64).round()
                as u32)
                .max(1);
            if image.width() != width || image.height() != height {
                let filter = if image.width() > width || image.height() > height {
                    FilterType::Lanczos3
                } else {
                    FilterType::Nearest
                };
                image = image.resize_exact(width, height, filter);
            }
        }
        ImageTransformation::CropAndScale {
            min_x,
            min_y,
            width,
            height,
            scale,
        } => {
            let cropped = image.crop_imm(min_x, min_y, width, height);
            image = cropped.resize_exact(width * scale, height * scale, FilterType::Nearest);
        }
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, ImageBuffer, Rgba, codecs::gif::GifEncoder};

    #[test]
    fn decodes_multiple_gif_frames_and_preserves_alpha() {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            let frames = [
                Frame::from_parts(
                    ImageBuffer::from_pixel(8, 4, Rgba([255, 0, 0, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(50, 1),
                ),
                Frame::from_parts(
                    ImageBuffer::from_pixel(8, 4, Rgba([0, 255, 0, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(75, 1),
                ),
            ];
            encoder.encode_frames(frames).unwrap();
        }

        let frames = decode_render_image(&bytes, ImageTransformation::Resize { width: 32, height: 32 }, false)
            .unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!((frames[0].buffer().width(), frames[0].buffer().height()), (32, 16));
    }

    #[test]
    fn pauses_animated_decoding_at_the_first_frame() {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            let frames = [
                Frame::from_parts(
                    ImageBuffer::from_pixel(4, 4, Rgba([255, 0, 0, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ),
                Frame::from_parts(
                    ImageBuffer::from_pixel(4, 4, Rgba([0, 255, 0, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ),
            ];
            encoder.encode_frames(frames).unwrap();
        }

        let frames = decode_render_image(&bytes, ImageTransformation::None, true).unwrap();
        assert_eq!(frames.len(), 1);
    }
}
