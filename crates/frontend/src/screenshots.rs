use std::{
    fs,
    io::Cursor,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{App, Global, RenderImage};
use image::{DynamicImage, Frame, ImageFormat, ImageReader, Limits, imageops::FilterType};
use lru::LruCache;
use rustc_hash::FxHashSet;

pub const THUMB_MAX_WIDTH: u32 = 360;
pub const THUMB_MAX_HEIGHT: u32 = 204;

pub const MAX_MEM_THUMBNAILS: usize = 200;
pub const MAX_DISK_CACHE_FILES: usize = 512;
pub const MAX_DISK_CACHE_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB

const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB
const MAX_SOURCE_DIMENSION: u32 = 16384;
const MAX_SOURCE_ALLOC: u64 = 256 * 1024 * 1024; // 256 MiB
const MAX_VIEWER_DIMENSION: u32 = 4096;

const CACHE_SUBDIR: &str = "cache/screenshots";

const SUPPORTED_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp"];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScreenshotCacheKey {
    pub path: PathBuf,
    pub file_size: u64,
    pub modified_unix_ms: u64,
}

impl ScreenshotCacheKey {
    /// Deterministic 128-bit hex key derived from path, file size, and modified time.
    /// Used as the on-disk thumbnail filename so any change invalidates the cache.
    pub fn disk_hash(&self) -> String {
        let mut h1: u64 = 0xcbf29ce484222325;
        let mut h2: u64 = 0x84222325cbf29ce4;

        let mut feed = |bytes: &[u8]| {
            for &b in bytes {
                h1 ^= u64::from(b);
                h1 = h1.wrapping_mul(0x100000001b3);
                h2 = h2.wrapping_mul(0x100000001b3);
                h2 ^= u64::from(b);
            }
        };

        feed(self.path.to_string_lossy().as_bytes());
        feed(&[0xff]);
        feed(&self.file_size.to_le_bytes());
        feed(&self.modified_unix_ms.to_le_bytes());

        format!("{h1:016x}{h2:016x}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenshotEntry {
    pub path: PathBuf,
    pub filename: String,
    pub lowercase_filename: String,
    pub file_size: u64,
    pub modified_unix_ms: u64,
    pub cache_key: ScreenshotCacheKey,
}

pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            SUPPORTED_EXTENSIONS.contains(&lower.as_str())
        })
}

fn system_time_to_unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Lists supported image files in `dir`, newest first by modified time.
/// Missing or unreadable folders return an empty `Vec`.
/// Zero-byte files (e.g. just created / still being written) are skipped.
pub fn list_screenshots(dir: &Path) -> Vec<ScreenshotEntry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut entries = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !is_supported_image_path(&path) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let file_size = metadata.len();
        if file_size == 0 {
            continue;
        }
        let Some(filename) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let modified_unix_ms = metadata
            .modified()
            .map(system_time_to_unix_ms)
            .unwrap_or(0);
        let cache_key = ScreenshotCacheKey {
            path: path.clone(),
            file_size,
            modified_unix_ms,
        };
        entries.push(ScreenshotEntry {
            path,
            lowercase_filename: filename.to_ascii_lowercase(),
            filename,
            file_size,
            modified_unix_ms,
            cache_key,
        });
    }

    sort_screenshots(&mut entries);
    entries
}

/// Sorts screenshots newest first by modified time, breaking ties by filename descending.
pub fn sort_screenshots(entries: &mut [ScreenshotEntry]) {
    entries.sort_by(|a, b| {
        b.modified_unix_ms
            .cmp(&a.modified_unix_ms)
            .then_with(|| b.lowercase_filename.cmp(&a.lowercase_filename))
            .then_with(|| b.filename.cmp(&a.filename))
    });
}

/// Filters screenshots by case-insensitive substring match against file name.
pub fn filter_screenshots<'a>(entries: &'a [ScreenshotEntry], query: &str) -> Vec<&'a ScreenshotEntry> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return entries.iter().collect();
    }
    entries
        .iter()
        .filter(|entry| entry.lowercase_filename.contains(&needle))
        .collect()
}

/// Global in-memory LRU cache and disk cache root for screenshot thumbnails.
pub struct ScreenshotThumbnailCache {
    disk_cache_dir: PathBuf,
    memory: LruCache<ScreenshotCacheKey, Arc<RenderImage>>,
    in_flight: FxHashSet<ScreenshotCacheKey>,
    failed: FxHashSet<ScreenshotCacheKey>,
}

impl Global for ScreenshotThumbnailCache {}

impl ScreenshotThumbnailCache {
    pub fn new(disk_cache_dir: PathBuf) -> Self {
        let cap = NonZeroUsize::new(MAX_MEM_THUMBNAILS).expect("non-zero cache capacity");
        Self {
            disk_cache_dir,
            memory: LruCache::new(cap),
            in_flight: FxHashSet::default(),
            failed: FxHashSet::default(),
        }
    }

    pub fn disk_cache_dir(&self) -> PathBuf {
        self.disk_cache_dir.clone()
    }

    pub fn get(&mut self, key: &ScreenshotCacheKey) -> Option<Arc<RenderImage>> {
        self.memory.get(key).cloned()
    }

    pub fn is_failed(&self, key: &ScreenshotCacheKey) -> bool {
        self.failed.contains(key)
    }

    pub fn mark_in_flight(&mut self, key: ScreenshotCacheKey) -> bool {
        self.in_flight.insert(key)
    }

    pub fn insert_ready(&mut self, key: ScreenshotCacheKey, image: Arc<RenderImage>, cx: &mut App) {
        self.in_flight.remove(&key);
        self.failed.remove(&key);
        if self.memory.len() >= MAX_MEM_THUMBNAILS
            && !self.memory.contains(&key)
            && let Some((_, evicted)) = self.memory.pop_lru()
        {
            cx.drop_image(evicted, None);
        }
        if let Some(replaced) = self.memory.put(key, image) {
            cx.drop_image(replaced, None);
        }
    }

    pub fn mark_failed(&mut self, key: ScreenshotCacheKey) {
        self.in_flight.remove(&key);
        self.failed.insert(key);
    }

    pub fn clear_in_flight(&mut self, key: &ScreenshotCacheKey) {
        self.in_flight.remove(key);
    }

    pub fn remove_key(&mut self, key: &ScreenshotCacheKey, cx: &mut App) {
        self.in_flight.remove(key);
        self.failed.remove(key);
        if let Some(image) = self.memory.pop(key) {
            cx.drop_image(image, None);
        }
    }
}

pub fn init(launcher_dir: PathBuf, cx: &mut App) {
    let cache_dir = launcher_dir.join(CACHE_SUBDIR);
    cx.set_global(ScreenshotThumbnailCache::new(cache_dir));
}

pub fn disk_cache_path(cache_dir: &Path, key: &ScreenshotCacheKey) -> PathBuf {
    cache_dir.join(format!("{}.png", key.disk_hash()))
}

/// Loads a cached thumbnail from disk (if present and decodable), or generates,
/// caches, and returns the decoded BGRA `Frame` ready for `RenderImage`.
pub fn load_or_create_thumbnail(
    cache_dir: &Path,
    key: &ScreenshotCacheKey,
) -> Result<Frame, String> {
    let cached_path = disk_cache_path(cache_dir, key);

    if let Ok(bytes) = fs::read(&cached_path) {
        match decode_bytes_to_bgra_frame(&bytes, THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT) {
            Ok(frame) => {
                return Ok(frame);
            },
            Err(_) => {
                // Corrupted cache entry; remove and regenerate.
                let _ = fs::remove_file(&cached_path);
            },
        }
    }

    let thumb = decode_image_file_bounded(&key.path, THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT)?;

    // Write thumbnail to disk cache atomically so interrupted writes never corrupt reads.
    if fs::create_dir_all(cache_dir).is_ok() {
        let mut png_bytes = Vec::new();
        if thumb
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .is_ok()
        {
            let tmp_path = cache_dir.join(format!("{}.tmp", key.disk_hash()));
            if fs::write(&tmp_path, &png_bytes).is_ok() {
                if fs::rename(&tmp_path, &cached_path).is_err() {
                    let _ = fs::remove_file(&tmp_path);
                } else {
                    prune_disk_cache(cache_dir, MAX_DISK_CACHE_FILES, MAX_DISK_CACHE_BYTES);
                }
            }
        }
    }

    Ok(dynamic_to_bgra_frame(thumb))
}

/// Removes oldest cached thumbnail files when the cache exceeds `max_files` or `max_bytes`.
pub fn prune_disk_cache(cache_dir: &Path, max_files: usize, max_bytes: u64) {
    let Ok(read_dir) = fs::read_dir(cache_dir) else {
        return;
    };

    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(size);
        files.push((path, size, modified));
    }

    if files.len() <= max_files && total_bytes <= max_bytes {
        return;
    }

    // Oldest first so we evict the least recently updated thumbnails.
    files.sort_by_key(|(_, _, modified)| *modified);

    let mut remaining_files = files.len();
    for (path, size, _) in files {
        if remaining_files <= max_files && total_bytes <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            remaining_files = remaining_files.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(size);
        }
    }
}

/// Decodes a full-size screenshot for the modal viewer, applying strict safety limits
/// and clamping very large images to GPU-safe dimensions.
pub fn decode_full_image(path: &Path) -> Result<Arc<RenderImage>, String> {
    let image = decode_image_file_bounded(path, MAX_VIEWER_DIMENSION, MAX_VIEWER_DIMENSION)?;
    let frame = dynamic_to_bgra_frame(image);
    Ok(Arc::new(RenderImage::new([frame])))
}

fn decode_image_file_bounded(
    path: &Path,
    max_width: u32,
    max_height: u32,
) -> Result<DynamicImage, String> {
    let metadata = fs::metadata(path).map_err(|err| format!("Failed to read file metadata: {err}"))?;
    if metadata.len() == 0 {
        return Err("Image file is empty or still being written.".to_string());
    }
    if metadata.len() > MAX_SOURCE_BYTES {
        return Err("Image file exceeds the 64 MiB limit.".to_string());
    }

    let bytes = fs::read(path).map_err(|err| format!("Failed to read image file: {err}"))?;
    decode_bytes_bounded(&bytes, max_width, max_height)
}

fn decode_bytes_to_bgra_frame(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<Frame, String> {
    let image = decode_bytes_bounded(bytes, max_width, max_height)?;
    Ok(dynamic_to_bgra_frame(image))
}

fn decode_bytes_bounded(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| format!("Unknown image format: {err}"))?;

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIMENSION);
    limits.max_image_height = Some(MAX_SOURCE_DIMENSION);
    limits.max_alloc = Some(MAX_SOURCE_ALLOC);
    reader.limits(limits);

    let mut image = reader
        .decode()
        .map_err(|err| format!("Unable to decode image: {err}"))?;

    if image.width() == 0 || image.height() == 0 {
        return Err("Image has invalid dimensions.".to_string());
    }

    if image.width() > max_width || image.height() > max_height {
        image = image.resize(max_width, max_height, FilterType::Triangle);
    }

    Ok(image)
}

fn dynamic_to_bgra_frame(image: DynamicImage) -> Frame {
    let mut rgba = image.into_rgba8();
    // GPUI RenderImage expects BGRA pixel order.
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Frame::new(rgba)
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use std::time::Duration;

    fn make_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pandora_screenshots_test_{}_{}_{}",
            name,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_png(path: &Path, width: u32, height: u32) {
        let img = ImageBuffer::from_pixel(width, height, Rgba([100u8, 150, 200, 255]));
        img.save_with_format(path, ImageFormat::Png).unwrap();
    }

    #[test]
    fn list_screenshots_handles_missing_and_empty_dirs() {
        let base = make_temp_dir("missing_empty");
        let missing = base.join("does_not_exist");
        assert!(list_screenshots(&missing).is_empty());

        let empty = base.join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(list_screenshots(&empty).is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn list_screenshots_filters_unsupported_and_empty_files() {
        let dir = make_temp_dir("filter_files");
        write_test_png(&dir.join("valid.png"), 4, 4);
        write_test_png(&dir.join("UPPER.PNG"), 4, 4);
        fs::write(dir.join("notes.txt"), b"hello").unwrap();
        fs::write(dir.join("empty.png"), b"").unwrap();
        fs::create_dir_all(dir.join("subdir.png")).unwrap();

        let items = list_screenshots(&dir);
        let names: Vec<&str> = items.iter().map(|i| i.filename.as_str()).collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"valid.png"));
        assert!(names.contains(&"UPPER.PNG"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sort_screenshots_orders_newest_first_with_deterministic_tiebreak() {
        let make_entry = |filename: &str, mtime: u64| ScreenshotEntry {
            path: PathBuf::from(filename),
            filename: filename.to_string(),
            lowercase_filename: filename.to_ascii_lowercase(),
            file_size: 100,
            modified_unix_ms: mtime,
            cache_key: ScreenshotCacheKey {
                path: PathBuf::from(filename),
                file_size: 100,
                modified_unix_ms: mtime,
            },
        };

        let mut entries = vec![
            make_entry("old.png", 100),
            make_entry("new_a.png", 300),
            make_entry("mid.png", 200),
            make_entry("new_b.png", 300),
        ];

        sort_screenshots(&mut entries);
        let names: Vec<&str> = entries.iter().map(|e| e.filename.as_str()).collect();
        assert_eq!(names, vec!["new_b.png", "new_a.png", "mid.png", "old.png"]);
    }

    #[test]
    fn filter_screenshots_is_case_insensitive_and_trimmed() {
        let make_entry = |filename: &str| ScreenshotEntry {
            path: PathBuf::from(filename),
            filename: filename.to_string(),
            lowercase_filename: filename.to_ascii_lowercase(),
            file_size: 100,
            modified_unix_ms: 100,
            cache_key: ScreenshotCacheKey {
                path: PathBuf::from(filename),
                file_size: 100,
                modified_unix_ms: 100,
            },
        };

        let entries = vec![
            make_entry("2026-01-01_12.00.00.png"),
            make_entry("Sunset_Castle.JPG"),
            make_entry("nether_portal.png"),
        ];

        assert_eq!(filter_screenshots(&entries, "").len(), 3);
        assert_eq!(filter_screenshots(&entries, "   ").len(), 3);
        let castle = filter_screenshots(&entries, "  CASTLE ");
        assert_eq!(castle.len(), 1);
        assert_eq!(castle[0].filename, "Sunset_Castle.JPG");
        assert!(filter_screenshots(&entries, "missing").is_empty());
    }

    #[test]
    fn cache_key_invalidates_on_path_size_or_mtime_change() {
        let base = ScreenshotCacheKey {
            path: PathBuf::from("/shots/a.png"),
            file_size: 1024,
            modified_unix_ms: 1_700_000_000_000,
        };
        let same = base.clone();
        let diff_path = ScreenshotCacheKey {
            path: PathBuf::from("/shots/b.png"),
            ..base.clone()
        };
        let diff_size = ScreenshotCacheKey {
            file_size: 2048,
            ..base.clone()
        };
        let diff_mtime = ScreenshotCacheKey {
            modified_unix_ms: 1_700_000_000_001,
            ..base.clone()
        };

        assert_eq!(base.disk_hash(), same.disk_hash());
        assert_ne!(base.disk_hash(), diff_path.disk_hash());
        assert_ne!(base.disk_hash(), diff_size.disk_hash());
        assert_ne!(base.disk_hash(), diff_mtime.disk_hash());
    }

    #[test]
    fn disk_cache_writes_reads_recovers_from_corruption_and_prunes() {
        let base = make_temp_dir("disk_cache");
        let shots = base.join("shots");
        let cache = base.join("cache");
        fs::create_dir_all(&shots).unwrap();

        let src = shots.join("big.png");
        write_test_png(&src, 640, 360);
        let entries = list_screenshots(&shots);
        let key = entries[0].cache_key.clone();

        // First call creates thumbnail on disk and scales it down to fit bounds.
        let frame = load_or_create_thumbnail(&cache, &key).unwrap();
        assert!(frame.buffer().width() <= THUMB_MAX_WIDTH);
        assert!(frame.buffer().height() <= THUMB_MAX_HEIGHT);

        let cached_file = disk_cache_path(&cache, &key);
        assert!(cached_file.is_file());

        // Corrupt the cached file and ensure it regenerates cleanly.
        fs::write(&cached_file, b"not a valid png").unwrap();
        let recovered = load_or_create_thumbnail(&cache, &key).unwrap();
        assert!(recovered.buffer().width() <= THUMB_MAX_WIDTH);

        // Verify pruning removes oldest files when count exceeds limit.
        let prune_dir = base.join("prune");
        fs::create_dir_all(&prune_dir).unwrap();
        for i in 0..4 {
            let p = prune_dir.join(format!("{i}.png"));
            fs::write(&p, vec![0u8; 64]).unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        prune_disk_cache(&prune_dir, 2, u64::MAX);
        let remaining: Vec<_> = fs::read_dir(&prune_dir).unwrap().flatten().collect();
        assert_eq!(remaining.len(), 2);

        // Verify pruning removes oldest files when byte size exceeds limit.
        prune_disk_cache(&prune_dir, 100, 64);
        let remaining_bytes: Vec<_> = fs::read_dir(&prune_dir).unwrap().flatten().collect();
        assert_eq!(remaining_bytes.len(), 1);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn corrupted_source_image_returns_error_instead_of_panicking() {
        let dir = make_temp_dir("corrupt_source");
        let bad = dir.join("corrupt.png");
        fs::write(&bad, b"definitely not an image").unwrap();

        let key = ScreenshotCacheKey {
            path: bad.clone(),
            file_size: 23,
            modified_unix_ms: 1,
        };
        assert!(load_or_create_thumbnail(&dir.join("cache"), &key).is_err());
        assert!(decode_full_image(&bad).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
