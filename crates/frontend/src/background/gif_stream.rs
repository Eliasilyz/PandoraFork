use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    time::Duration,
};

use image::{
    AnimationDecoder, ImageDecoder, ImageFormat, Rgba,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
};

use super::blur::downscale_bgra;

const MAX_SOURCE_DIMENSION: u32 = 8192;
const MAX_OUTPUT_DIMENSION: u32 = 1920;

pub struct AnimatedImageFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub delay: Duration,
}

enum DecoderIter {
    Gif(Box<dyn Iterator<Item = image::ImageResult<image::Frame>>>),
    WebP(Box<dyn Iterator<Item = image::ImageResult<image::Frame>>>),
}

/// Streaming animated GIF / animated WebP decoder that reads lazily from disk
/// without buffering all decoded frames in RAM.
pub struct StreamingAnimatedImage {
    path: PathBuf,
    is_webp: bool,
    iter: DecoderIter,
}

impl StreamingAnimatedImage {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|err| format!("Unable to open image: {err}"))?;
        let mut reader = BufReader::new(file);

        let mut header = [0u8; 32];
        let read_len = std::io::Read::read(&mut reader, &mut header)
            .map_err(|err| format!("Unable to read image header: {err}"))?;
        let format = image::guess_format(&header[..read_len])
            .map_err(|err| format!("Unsupported image format: {err}"))?;

        let is_webp = format == ImageFormat::WebP;
        let iter = open_iter(path, is_webp)?;

        Ok(Self {
            path: path.to_path_buf(),
            is_webp,
            iter,
        })
    }

    pub fn next_frame(&mut self) -> Result<AnimatedImageFrame, String> {
        for attempt in 0..2 {
            let next = match &mut self.iter {
                DecoderIter::Gif(iter) | DecoderIter::WebP(iter) => iter.next(),
            };
            match next {
                Some(Ok(mut frame)) => {
                    let delay = Duration::from(frame.delay());
                    // GIF delays of 0ms or 10ms are clamped by browsers to 100ms / 20ms.
                    let delay = if delay < Duration::from_millis(20) {
                        Duration::from_millis(100)
                    } else {
                        delay.min(Duration::from_secs(5))
                    };
                    let width = frame.buffer().width();
                    let height = frame.buffer().height();
                    for pixel in frame.buffer_mut().chunks_exact_mut(4) {
                        pixel.swap(0, 2);
                    }
                    let raw = frame.into_buffer().into_raw();
                    let (out_w, out_h, bgra) = if width.max(height) > MAX_OUTPUT_DIMENSION {
                        downscale_bgra(&raw, width, height, MAX_OUTPUT_DIMENSION)
                    } else {
                        (width, height, raw)
                    };
                    return Ok(AnimatedImageFrame {
                        width: out_w,
                        height: out_h,
                        bgra,
                        delay,
                    });
                },
                Some(Err(err)) => {
                    return Err(format!("Failed to decode animated frame: {err}"));
                },
                None if attempt == 0 => {
                    self.iter = open_iter(&self.path, self.is_webp)?;
                },
                None => {
                    return Err("Animated image contains no decodable frames".to_string());
                },
            }
        }
        Err("Animated image contains no decodable frames".to_string())
    }
}

fn open_iter(path: &Path, is_webp: bool) -> Result<DecoderIter, String> {
    let file = File::open(path).map_err(|err| format!("Unable to open animated image: {err}"))?;
    let reader = BufReader::new(file);

    if is_webp {
        let mut decoder =
            WebPDecoder::new(reader).map_err(|err| format!("Invalid WebP file: {err}"))?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 || w > MAX_SOURCE_DIMENSION || h > MAX_SOURCE_DIMENSION {
            return Err(format!(
                "Image dimensions ({w}x{h}) exceed supported limit ({MAX_SOURCE_DIMENSION}px)"
            ));
        }
        let _ = decoder.set_background_color(Rgba([0, 0, 0, 0]));
        Ok(DecoderIter::WebP(Box::new(decoder.into_frames())))
    } else {
        let decoder =
            GifDecoder::new(reader).map_err(|err| format!("Invalid GIF file: {err}"))?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 || w > MAX_SOURCE_DIMENSION || h > MAX_SOURCE_DIMENSION {
            return Err(format!(
                "GIF dimensions ({w}x{h}) exceed supported limit ({MAX_SOURCE_DIMENSION}px)"
            ));
        }
        Ok(DecoderIter::Gif(Box::new(decoder.into_frames())))
    }
}

/// Checks whether a file on disk is a multi-frame animated WebP or GIF.
pub fn is_animated_file(path: &Path, format: ImageFormat) -> Result<bool, String> {
    match format {
        ImageFormat::Gif => Ok(true),
        ImageFormat::WebP => {
            let file = File::open(path).map_err(|err| format!("Unable to open WebP: {err}"))?;
            let decoder = WebPDecoder::new(BufReader::new(file))
                .map_err(|err| format!("Invalid WebP file: {err}"))?;
            Ok(decoder.has_animation())
        },
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, ImageBuffer, codecs::gif::GifEncoder};

    #[test]
    fn streams_and_loops_multi_frame_gif_lazily() {
        let dir = std::env::temp_dir().join("pandora_gif_stream_test");
        let _ = std::fs::create_dir_all(&dir);
        let gif_path = dir.join("test_anim.gif");

        {
            let file = File::create(&gif_path).unwrap();
            let mut encoder = GifEncoder::new(file);
            let f1 = Frame::from_parts(
                ImageBuffer::from_pixel(16, 12, Rgba([255, 0, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(50, 1),
            );
            let f2 = Frame::from_parts(
                ImageBuffer::from_pixel(16, 12, Rgba([0, 255, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(60, 1),
            );
            encoder.encode_frames([f1, f2]).unwrap();
        }

        assert!(is_animated_file(&gif_path, ImageFormat::Gif).unwrap());
        let mut stream = StreamingAnimatedImage::open(&gif_path).unwrap();
        let first = stream.next_frame().unwrap();
        let second = stream.next_frame().unwrap();
        let looped = stream.next_frame().unwrap();
        assert_eq!((first.width, first.height), (16, 12));
        assert_eq!((second.width, second.height), (16, 12));
        assert_eq!((looped.width, looped.height), (16, 12));
        // Verify BGRA byte order (first frame is red -> B=0, G=0, R=255, A=255)
        assert_eq!(&first.bgra[0..4], &[0, 0, 255, 255]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
