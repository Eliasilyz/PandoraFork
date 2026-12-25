use std::{
    io::Cursor,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, bail};
use image::{ImageFormat, ImageReader, Limits};

const MAX_CLIPBOARD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CLIPBOARD_DIMENSION: u32 = 16384;
const MAX_CLIPBOARD_ALLOC: u64 = 256 * 1024 * 1024;

/// Validates that `filename` is a single normal path component and resolves
/// to a regular file strictly inside `screenshots_dir`.
pub fn validate_screenshot_path(screenshots_dir: &Path, filename: &str) -> anyhow::Result<PathBuf> {
    if filename.is_empty() {
        bail!("Screenshot filename cannot be empty.");
    }

    let mut components = Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => bail!("Invalid screenshot filename."),
    }

    let candidate = screenshots_dir.join(filename);
    if !candidate.is_file() {
        bail!("Screenshot file does not exist.");
    }

    let canonical_dir = screenshots_dir
        .canonicalize()
        .context("Failed to access screenshots directory")?;
    let canonical_file = candidate
        .canonicalize()
        .context("Failed to access screenshot file")?;

    if !canonical_file.starts_with(&canonical_dir) || canonical_file == canonical_dir {
        bail!("Refusing to access path outside screenshots directory.");
    }

    Ok(canonical_file)
}

/// Deletes a screenshot file, optionally moving it to the system recycle bin / trash.
/// Never silently falls back to permanent deletion if `move_to_trash` is true.
pub fn delete_screenshot(
    screenshots_dir: &Path,
    filename: &str,
    move_to_trash: bool,
) -> anyhow::Result<()> {
    let canonical_file = validate_screenshot_path(screenshots_dir, filename)?;

    if move_to_trash {
        crate::worlds::move_path_to_trash(&canonical_file)
    } else {
        std::fs::remove_file(&canonical_file).context("Failed to delete screenshot file")
    }
}

/// Opens the screenshots folder and selects `filename` where supported by the OS.
pub fn reveal_screenshot(screenshots_dir: &Path, filename: &str) -> anyhow::Result<()> {
    let canonical_file = validate_screenshot_path(screenshots_dir, filename)?;
    reveal_path(&canonical_file)
}

#[cfg(target_os = "windows")]
fn reveal_path(path: &Path) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;

    let clean = strip_verbatim_prefix(path);
    let arg = format!("/select,\"{}\"", clean.to_string_lossy());
    std::process::Command::new("explorer.exe")
        .raw_arg(arg)
        .spawn()
        .context("Failed to launch Explorer")?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn reveal_path(path: &Path) -> anyhow::Result<()> {
    std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()
        .context("Failed to launch Finder")?;
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn reveal_path(path: &Path) -> anyhow::Result<()> {
    let uri = format!("file://{}", path.to_string_lossy());
    let dbus_result = std::process::Command::new("dbus-send")
        .arg("--session")
        .arg("--print-reply")
        .arg("--dest=org.freedesktop.FileManager1")
        .arg("/org/freedesktop/FileManager1")
        .arg("org.freedesktop.FileManager1.ShowItems")
        .arg(format!("array:string:{uri}"))
        .arg("string:")
        .status();

    if let Ok(status) = dbus_result
        && status.success()
    {
        return Ok(());
    }

    let parent = path
        .parent()
        .context("Failed to resolve screenshots directory")?;
    open::that_detached(parent).context("Failed to open screenshots directory")?;
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn reveal_path(path: &Path) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .context("Failed to resolve screenshots directory")?;
    open::that_detached(parent).context("Failed to open screenshots directory")?;
    Ok(())
}

/// Copies the image content of a screenshot to the system clipboard.
pub fn copy_screenshot_to_clipboard(screenshots_dir: &Path, filename: &str) -> anyhow::Result<()> {
    let canonical_file = validate_screenshot_path(screenshots_dir, filename)?;
    let metadata = std::fs::metadata(&canonical_file).context("Failed to read screenshot metadata")?;
    if metadata.len() == 0 {
        bail!("Screenshot file is empty.");
    }
    if metadata.len() > MAX_CLIPBOARD_BYTES {
        bail!("Screenshot file is too large to copy to clipboard.");
    }

    let bytes = std::fs::read(&canonical_file).context("Failed to read screenshot file")?;
    let mut reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .context("Failed to detect screenshot format")?;

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_CLIPBOARD_DIMENSION);
    limits.max_image_height = Some(MAX_CLIPBOARD_DIMENSION);
    limits.max_alloc = Some(MAX_CLIPBOARD_ALLOC);
    reader.limits(limits);

    let img = reader
        .decode()
        .context("Failed to decode screenshot image")?;

    let mut png_bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .context("Failed to encode screenshot as PNG")?;

    let rgba = img.to_rgba8();
    copy_image_platform(rgba.width(), rgba.height(), rgba.as_raw(), &png_bytes)
}

#[cfg(target_os = "windows")]
fn copy_image_platform(width: u32, height: u32, rgba: &[u8], png_bytes: &[u8]) -> anyhow::Result<()> {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
    };
    use windows::core::w;

    const CF_DIB: u32 = 8;

    let dib = build_dib_bytes(width, height, rgba);

    unsafe {
        OpenClipboard(None).context("Failed to open Windows clipboard")?;
        let close_guard = scopeguard::guard((), |_| {
            let _ = CloseClipboard();
        });

        EmptyClipboard().context("Failed to clear Windows clipboard")?;

        set_clipboard_global(CF_DIB, &dib)?;

        let png_format = RegisterClipboardFormatW(w!("PNG"));
        if png_format != 0 {
            let _ = set_clipboard_global(png_format, png_bytes);
        }

        drop(close_guard);
    }

    Ok(())
}

#[cfg(target_os = "windows")]
unsafe fn set_clipboard_global(format: u32, data: &[u8]) -> anyhow::Result<()> {
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL},
        System::{
            DataExchange::SetClipboardData,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };

    let hmem: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len()) }
        .context("Failed to allocate clipboard memory")?;

    let ptr = unsafe { GlobalLock(hmem) } as *mut u8;
    if ptr.is_null() {
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
        bail!("Failed to lock clipboard memory");
    }

    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        let _ = GlobalUnlock(hmem);
    }

    // On success, the system owns the HGLOBAL; do not free it.
    let res = unsafe { SetClipboardData(format, Some(HANDLE(hmem.0))) };
    if res.is_err() {
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
        bail!("Failed to set clipboard image data");
    }

    Ok(())
}

/// Builds a bottom-up 32-bit BI_RGB DIB buffer (BITMAPINFOHEADER + BGRA pixels)
/// compatible with `CF_DIB` on Windows.
#[cfg(target_os = "windows")]
fn build_dib_bytes(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};

    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let pixel_bytes = (width as usize) * (height as usize) * 4;
    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: width as i32,
        biHeight: height as i32, // positive = bottom-up
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: pixel_bytes as u32,
        ..Default::default()
    };

    let mut out = Vec::with_capacity(header_size + pixel_bytes);
    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            (&header as *const BITMAPINFOHEADER).cast::<u8>(),
            header_size,
        )
    };
    out.extend_from_slice(header_bytes);

    let row_len = (width as usize) * 4;
    for y in (0..height as usize).rev() {
        let row = &rgba[y * row_len..(y + 1) * row_len];
        for px in row.chunks_exact(4) {
            out.push(px[2]); // B
            out.push(px[1]); // G
            out.push(px[0]); // R
            out.push(px[3]); // A
        }
    }

    out
}

#[cfg(target_os = "macos")]
fn copy_image_platform(_width: u32, _height: u32, _rgba: &[u8], png_bytes: &[u8]) -> anyhow::Result<()> {
    let temp_path = std::env::temp_dir().join(format!(
        "pandora-screenshot-{}.png",
        std::process::id()
    ));
    std::fs::write(&temp_path, png_bytes).context("Failed to write temporary PNG for clipboard")?;
    let _cleanup = scopeguard::guard(temp_path.clone(), |p| {
        let _ = std::fs::remove_file(p);
    });

    let escaped = temp_path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let script = format!("set the clipboard to (read (POSIX file \"{escaped}\") as «class PNGf»)");
    let status = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .status()
        .context("Failed to run osascript to copy image to clipboard")?;
    if !status.success() {
        bail!("Failed to copy image to clipboard using osascript.");
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn copy_image_platform(_width: u32, _height: u32, _rgba: &[u8], png_bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let try_tool = |program: &str, args: &[&str]| -> anyhow::Result<bool> {
        let mut child = match Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err).with_context(|| format!("Failed to launch {program}")),
        };

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(png_bytes)
                .with_context(|| format!("Failed to pipe PNG to {program}"))?;
        }
        let status = child
            .wait()
            .with_context(|| format!("Failed to wait for {program}"))?;
        Ok(status.success())
    };

    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && try_tool("wl-copy", &["--type", "image/png"])?
    {
        return Ok(());
    }
    if try_tool("xclip", &["-selection", "clipboard", "-t", "image/png"])? {
        return Ok(());
    }
    if try_tool("wl-copy", &["--type", "image/png"])? {
        return Ok(());
    }

    bail!("Image clipboard copy requires 'wl-copy' (Wayland) or 'xclip' (X11) on Linux.")
}

#[cfg(not(any(windows, unix)))]
fn copy_image_platform(_width: u32, _height: u32, _rgba: &[u8], _png_bytes: &[u8]) -> anyhow::Result<()> {
    bail!("Copying images to the clipboard is not supported on this platform.");
}

#[cfg(target_os = "windows")]
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}
