use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, bail};
use bridge::{instance::InstanceWorldSummary, safe_path::SafePath};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use schema::unique_bytes::UniqueBytes;

#[derive(Debug, Clone)]
pub struct WorldMetadata {
    pub title: Arc<str>,
    pub subtitle: Arc<str>,
    pub last_played: i64,
    pub game_mode: Option<Arc<str>>,
    pub version: Option<Arc<str>>,
    pub icon: Option<UniqueBytes>,
}

pub fn format_game_mode(game_type: Option<i32>, hardcore: bool) -> Option<&'static str> {
    if hardcore {
        return Some("Hardcore");
    }
    match game_type {
        Some(0) => Some("Survival"),
        Some(1) => Some("Creative"),
        Some(2) => Some("Adventure"),
        Some(3) => Some("Spectator"),
        _ => None,
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

pub fn calculate_dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_file() {
                if let Ok(meta) = entry.metadata() {
                    total = total.saturating_add(meta.len());
                }
            } else if file_type.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    total
}

pub fn load_world_summary(folder: &Path, relative_path: SafePath) -> anyhow::Result<InstanceWorldSummary> {
    let path = relative_path.to_path(folder);
    let level_dat_path = path.join("level.dat");
    if !level_dat_path.is_file() {
        bail!("level.dat doesn't exist");
    }

    let compressed = std::fs::read(&level_dat_path)?;
    let mut decoder = GzDecoder::new(compressed.as_slice());
    let mut decompressed = Vec::new();
    decoder.read_to_end(&mut decompressed)?;

    let mut nbt_data = decompressed.as_slice();
    let result = nbt::decode::read_named(&mut nbt_data)?;

    let root = result.as_compound().context("Unable to get root compound")?;
    let data = root.find_compound("Data").context("Unable to get Data")?;
    let last_played: i64 = data.find_numeric("LastPlayed").unwrap_or(0);
    let level_name = data.find_string("LevelName").cloned().unwrap_or_default();
    let game_type: Option<i32> = data.find_numeric("GameType");
    let hardcore = data.find_byte("hardcore").is_some_and(|v| *v != 0);
    let game_mode = format_game_mode(game_type, hardcore).map(Arc::from);
    let version = data
        .find_compound("Version")
        .and_then(|v| v.find_string("Name").map(|s| Arc::from(s.as_str())));

    let folder_name = path
        .file_name()
        .context("Unable to get filename")?
        .to_string_lossy();

    let subtitle = if let Some(date_time) = chrono::DateTime::from_timestamp_millis(last_played)
        && last_played > 0
    {
        let date_time = date_time.with_timezone(&chrono::Local);
        format!("{} ({})", folder_name, date_time.format("%d/%m/%Y %H:%M")).into()
    } else {
        format!("{}", folder_name).into()
    };

    let title = if level_name.trim().is_empty() {
        folder_name.into_owned().into()
    } else {
        level_name.into()
    };

    let icon_path = path.join("icon.png");
    let icon = if icon_path.is_file() {
        std::fs::read(icon_path).map(UniqueBytes::from).ok()
    } else {
        None
    };

    Ok(InstanceWorldSummary {
        title,
        subtitle,
        relative_path,
        last_played,
        game_mode,
        version,
        folder_size_bytes: None,
        png_icon: icon,
    })
}

/// Renames a world by updating `Data.LevelName` in `level.dat` atomically, preserving all other tags.
pub fn rename_world(saves_path: &Path, relative_path: &SafePath, new_name: &str) -> anyhow::Result<()> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        bail!("World name cannot be empty.");
    }

    let world_dir = relative_path.to_path(saves_path);
    if !world_dir.is_dir() {
        bail!("World folder does not exist.");
    }

    let level_dat_path = world_dir.join("level.dat");
    if !level_dat_path.is_file() {
        bail!("World level.dat does not exist.");
    }

    let compressed = std::fs::read(&level_dat_path).context("Failed to read level.dat")?;
    let mut decoder = GzDecoder::new(compressed.as_slice());
    let mut decompressed = Vec::new();
    decoder
        .read_to_end(&mut decompressed)
        .context("Failed to decompress level.dat")?;

    let mut nbt_data = decompressed.as_slice();
    let mut nbt = nbt::decode::read_named(&mut nbt_data).context("Failed to decode level.dat")?;

    {
        let mut root = nbt.as_compound_mut().context("Unable to get root compound")?;
        let mut data = root.find_compound_mut("Data").context("Unable to get Data compound")?;
        data.insert_string("LevelName", trimmed.to_string());
    }

    let encoded = nbt::encode::write_named(&nbt);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&encoded).context("Failed to compress level.dat")?;
    let recompressed = encoder.finish().context("Failed to finalize gzip stream")?;

    crate::fs::write_safe(&level_dat_path, &recompressed).context("Failed to write level.dat")?;
    Ok(())
}

/// Deletes a world folder, optionally moving it to the system recycle bin / trash.
/// Never silently falls back to permanent deletion if `move_to_trash` is true.
pub fn delete_world(saves_path: &Path, relative_path: &SafePath, move_to_trash: bool) -> anyhow::Result<()> {
    let world_dir = relative_path.to_path(saves_path);
    if !world_dir.is_dir() {
        bail!("World folder does not exist.");
    }

    // Ensure the resolved path is strictly inside saves_path.
    let canonical_saves = saves_path.canonicalize().context("Failed to access saves directory")?;
    let canonical_world = world_dir.canonicalize().context("Failed to access world directory")?;
    if !canonical_world.starts_with(&canonical_saves) || canonical_world == canonical_saves {
        bail!("Refusing to delete path outside saves directory.");
    }

    if move_to_trash {
        move_path_to_trash(&canonical_world)
    } else {
        std::fs::remove_dir_all(&canonical_world).context("Failed to delete world folder")
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn move_path_to_trash(path: &Path) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };

    // Strip extended-length prefix (\\?\) if present, since SHFileOperationW handles regular paths better.
    let clean_path = strip_verbatim_prefix(path);
    let mut wide: Vec<u16> = clean_path.as_os_str().encode_wide().collect();
    wide.push(0);
    wide.push(0); // Double null terminator required by SHFILEOPSTRUCTW.

    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(wide.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };

    let result = unsafe { SHFileOperationW(&mut op) };
    if result != 0 {
        bail!("Windows Recycle Bin operation failed with code {result}.");
    }
    if op.fAnyOperationsAborted.as_bool() {
        bail!("Move to Recycle Bin was aborted.");
    }
    Ok(())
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

#[cfg(target_os = "macos")]
pub(crate) fn move_path_to_trash(path: &Path) -> anyhow::Result<()> {
    let escaped = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("tell application \"Finder\" to delete POSIX file \"{escaped}\"");
    let status = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .status()
        .context("Failed to run osascript to move world to Trash")?;
    if !status.success() {
        bail!("Failed to move world to Trash.");
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn move_path_to_trash(path: &Path) -> anyhow::Result<()> {
    let status = std::process::Command::new("gio")
        .arg("trash")
        .arg(path)
        .status()
        .context("Failed to run 'gio trash' to move world to Trash")?;
    if !status.success() {
        bail!("Failed to move world to Trash using gio.");
    }
    Ok(())
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn move_path_to_trash(_path: &Path) -> anyhow::Result<()> {
    bail!("Moving to trash is not supported on this platform.");
}

/// Imports a Minecraft world from a directory or a `.zip` archive into `saves_path`.
/// Safely handles duplicate names by appending ` (1)`, ` (2)`, etc.
/// Returns the created destination folder name.
pub fn import_world(saves_path: &Path, source: &Path) -> anyhow::Result<String> {
    std::fs::create_dir_all(saves_path).context("Failed to create saves directory")?;

    if source.is_dir() {
        import_world_from_dir(saves_path, source)
    } else if source.is_file() {
        let is_zip = source
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
        if !is_zip {
            bail!("Unsupported world import file. Select a world folder or a .zip archive.");
        }
        import_world_from_zip(saves_path, source)
    } else {
        bail!("Selected world path does not exist.");
    }
}

fn find_world_root_in_dir(source: &Path) -> anyhow::Result<PathBuf> {
    if source.join("level.dat").is_file() {
        return Ok(source.to_path_buf());
    }

    let mut subdirs = Vec::new();
    for entry in std::fs::read_dir(source).context("Failed to read source folder")? {
        let entry = entry?;
        if entry.path().is_dir() && entry.path().join("level.dat").is_file() {
            subdirs.push(entry.path());
        }
    }

    match subdirs.len() {
        1 => Ok(subdirs.remove(0)),
        0 => bail!("Selected folder does not contain a valid Minecraft world (missing level.dat)."),
        _ => bail!("Selected folder contains multiple worlds. Please select a single world folder."),
    }
}

fn sanitize_world_folder_name(raw: &str) -> String {
    let cleaned = sanitize_filename::sanitize(raw.trim());
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "Imported World".to_string()
    } else {
        cleaned
    }
}

fn import_world_from_dir(saves_path: &Path, source: &Path) -> anyhow::Result<String> {
    let world_root = find_world_root_in_dir(source)?;
    let desired_name = world_root
        .file_name()
        .map(|n| sanitize_world_folder_name(&n.to_string_lossy()))
        .unwrap_or_else(|| "Imported World".to_string());

    let unique = crate::fs::unique_name(saves_path, &desired_name, true).into_owned();
    let dest = saves_path.join(&unique);

    std::fs::create_dir(&dest).context("Failed to create destination world folder")?;
    if let Err(err) = crate::fs::copy_content_recursive(&world_root, &dest, true, &|_, _| {}) {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(err).context("Failed to copy world folder");
    }

    Ok(unique)
}

fn import_world_from_zip(saves_path: &Path, zip_path: &Path) -> anyhow::Result<String> {
    let file = std::fs::File::open(zip_path).context("Failed to open world zip file")?;
    let mut archive = zip::ZipArchive::new(file).context("Invalid or corrupted zip archive")?;

    // Find level.dat inside the zip (either at root or inside a single top-level folder).
    let mut level_dat_prefix: Option<String> = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let Some(safe) = entry.enclosed_name() else {
            continue;
        };
        let components: Vec<_> = safe.components().collect();
        if components.len() == 1 && components[0].as_os_str() == "level.dat" {
            level_dat_prefix = Some(String::new());
            break;
        } else if components.len() == 2 && components[1].as_os_str() == "level.dat" {
            if level_dat_prefix.is_some() {
                bail!("Zip archive contains multiple worlds (multiple level.dat files).");
            }
            level_dat_prefix = Some(format!("{}/", components[0].as_os_str().to_string_lossy()));
        }
    }

    let Some(prefix) = level_dat_prefix else {
        bail!("Zip archive does not contain a valid Minecraft world (missing level.dat).");
    };

    let raw_name = if !prefix.is_empty() {
        prefix.trim_end_matches('/').to_string()
    } else {
        zip_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Imported World".to_string())
    };
    let desired_name = sanitize_world_folder_name(&raw_name);
    let unique = crate::fs::unique_name(saves_path, &desired_name, true).into_owned();
    let dest = saves_path.join(&unique);

    std::fs::create_dir(&dest).context("Failed to create destination world folder")?;

    let extract_result: anyhow::Result<()> = (|| {
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let Some(enclosed) = entry.enclosed_name() else {
                bail!("Zip archive contains an unsafe path entry.");
            };
            let rel_str = enclosed.to_string_lossy().replace('\\', "/");
            let stripped = if prefix.is_empty() {
                rel_str.as_str()
            } else if let Some(rest) = rel_str.strip_prefix(&prefix) {
                rest
            } else {
                continue;
            };
            if stripped.is_empty() {
                continue;
            }
            let out_path = dest.join(stripped);
            if entry.is_dir() {
                std::fs::create_dir_all(&out_path)?;
            } else {
                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out_file = std::fs::File::create(&out_path)?;
                std::io::copy(&mut entry, &mut out_file)?;
            }
        }
        Ok(())
    })();

    if let Err(err) = extract_result {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(err).context("Failed to extract world zip archive");
    }

    Ok(unique)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nbt::NBT;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pandora_worlds_test_{}_{}_{}",
            name,
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_level_dat(world_dir: &Path, level_name: &str, game_type: i32, hardcore: bool, version: &str) {
        std::fs::create_dir_all(world_dir).unwrap();
        let mut nbt = NBT::new();
        {
            let mut root = nbt.as_compound_mut().unwrap();
            let mut data = root.create_compound("Data");
            data.insert_string("LevelName", level_name.to_string());
            data.insert_long("LastPlayed", 1_700_000_000_000);
            data.insert_int("GameType", game_type);
            data.insert_byte("hardcore", i8::from(hardcore));
            data.insert_long("Seed", 9876543210); // unknown/preserved field
            let mut ver = data.create_compound("Version");
            ver.insert_string("Name", version.to_string());
        }
        let encoded = nbt::encode::write_named(&nbt);
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&encoded).unwrap();
        std::fs::write(world_dir.join("level.dat"), gz.finish().unwrap()).unwrap();
    }

    #[test]
    fn load_and_rename_world_preserves_unknown_tags() {
        let saves = temp_dir("rename");
        let world_dir = saves.join("MyWorld");
        write_level_dat(&world_dir, "Old Name", 0, false, "1.21.4");
        std::fs::write(world_dir.join("extra.bin"), vec![1u8; 256]).unwrap();

        let rel = SafePath::new("MyWorld").unwrap();
        let summary = load_world_summary(&saves, rel.clone()).unwrap();
        assert_eq!(&*summary.title, "Old Name");
        assert_eq!(summary.game_mode.as_deref(), Some("Survival"));
        assert_eq!(summary.version.as_deref(), Some("1.21.4"));
        assert!(calculate_dir_size(&world_dir) >= 256);

        rename_world(&saves, &rel, "  New Name  ").unwrap();
        let updated = load_world_summary(&saves, rel).unwrap();
        assert_eq!(&*updated.title, "New Name");

        // Verify extra field Seed was preserved.
        let compressed = std::fs::read(world_dir.join("level.dat")).unwrap();
        let mut dec = GzDecoder::new(compressed.as_slice());
        let mut raw = Vec::new();
        dec.read_to_end(&mut raw).unwrap();
        let nbt = nbt::decode::read_named(&mut raw.as_slice()).unwrap();
        let root = nbt.as_compound().unwrap();
        let data = root.find_compound("Data").unwrap();
        assert_eq!(data.find_long("Seed"), Some(&9876543210));

        // Empty rename must fail.
        assert!(rename_world(&saves, &SafePath::new("MyWorld").unwrap(), "   ").is_err());

        let _ = std::fs::remove_dir_all(&saves);
    }

    #[test]
    fn import_world_from_folder_and_zip_handles_duplicates() {
        let saves = temp_dir("import_saves");
        let src_parent = temp_dir("import_src");
        let src_world = src_parent.join("CoolWorld");
        write_level_dat(&src_world, "Cool World", 1, false, "1.21.4");

        // First import from folder.
        let imported1 = import_world(&saves, &src_world).unwrap();
        assert_eq!(imported1, "CoolWorld");
        assert!(saves.join("CoolWorld").join("level.dat").is_file());

        // Second import from same folder must not overwrite the first.
        let imported2 = import_world(&saves, &src_world).unwrap();
        assert_ne!(imported2, imported1);
        assert!(saves.join(&imported2).join("level.dat").is_file());

        // Import from zip archive containing nested world folder.
        let zip_path = src_parent.join("CoolWorld.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("CoolWorld/level.dat", options).unwrap();
            writer
                .write_all(&std::fs::read(src_world.join("level.dat")).unwrap())
                .unwrap();
            writer.finish().unwrap();
        }
        let imported3 = import_world(&saves, &zip_path).unwrap();
        assert_ne!(imported3, imported1);
        assert_ne!(imported3, imported2);
        assert!(saves.join(&imported3).join("level.dat").is_file());

        // Permanent delete removes only the targeted world.
        delete_world(&saves, &SafePath::new(&imported3).unwrap(), false).unwrap();
        assert!(!saves.join(&imported3).exists());
        assert!(saves.join(&imported1).exists());

        let _ = std::fs::remove_dir_all(&saves);
        let _ = std::fs::remove_dir_all(&src_parent);
    }

    #[test]
    fn import_rejects_invalid_zip_without_level_dat() {
        let saves = temp_dir("bad_zip_saves");
        let src_parent = temp_dir("bad_zip_src");
        let zip_path = src_parent.join("not_a_world.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("random.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"hello").unwrap();
            writer.finish().unwrap();
        }

        assert!(import_world(&saves, &zip_path).is_err());
        assert_eq!(std::fs::read_dir(&saves).unwrap().count(), 0);

        let _ = std::fs::remove_dir_all(&saves);
        let _ = std::fs::remove_dir_all(&src_parent);
    }
}
