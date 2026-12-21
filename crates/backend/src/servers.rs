use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use bridge::instance::{format_normalized_server_address, normalize_server_name};
use nbt::{CompoundRefMut, ListRefMut, NBT, TAG_COMPOUND_ID};

pub const BACKUP_EXTENSION: &str = "bak";

#[derive(Debug, Clone)]
pub struct RawServerEntry {
    pub nbt_index: usize,
    pub name: String,
    pub ip: String,
    pub hidden: bool,
    pub accept_textures: Option<bool>,
    pub icon_base64: Option<String>,
}

/// Returns the backup path next to `servers.dat` (`servers.dat.bak`).
pub fn backup_path_for(servers_dat_path: &Path) -> PathBuf {
    let file_name = servers_dat_path
        .file_name()
        .map(|n| format!("{}.{BACKUP_EXTENSION}", n.to_string_lossy()))
        .unwrap_or_else(|| format!("servers.dat.{BACKUP_EXTENSION}"));
    match servers_dat_path.parent() {
        Some(parent) => parent.join(file_name),
        None => PathBuf::from(file_name),
    }
}

/// Reads an uncompressed `servers.dat` file.
///
/// - Missing or empty file returns `Ok(None)` so callers can safely start fresh.
/// - Non-empty invalid/corrupted NBT returns `Err(...)` so callers NEVER overwrite user data.
pub fn read_servers_nbt(path: &Path) -> anyhow::Result<Option<NBT>> {
    if !path.exists() {
        return Ok(None);
    }
    if !path.is_file() {
        bail!("servers.dat exists but is not a file");
    }

    let raw = std::fs::read(path).context("Failed to read servers.dat")?;
    if raw.is_empty() {
        return Ok(None);
    }

    let mut slice = raw.as_slice();
    let nbt = nbt::decode::read_named(&mut slice).context("servers.dat contains invalid or corrupted NBT data")?;
    if nbt.as_compound().is_none() {
        bail!("servers.dat root tag must be a compound");
    }

    Ok(Some(nbt))
}

/// Creates a backup copy of the existing `servers.dat` before the first write.
/// If a backup already exists, it is left untouched to preserve the original state.
pub fn backup_before_first_write(path: &Path) -> std::io::Result<Option<PathBuf>> {
    if !path.is_file() {
        return Ok(None);
    }
    let metadata = std::fs::metadata(path)?;
    if metadata.len() == 0 {
        return Ok(None);
    }

    let backup_path = backup_path_for(path);
    if backup_path.exists() {
        return Ok(Some(backup_path));
    }

    std::fs::copy(path, &backup_path)?;
    Ok(Some(backup_path))
}

/// Saves `nbt` to `path` atomically (temp file + sync + rename), creating a backup before the first write.
pub fn write_servers_nbt_atomic(path: &Path, nbt: &NBT) -> std::io::Result<()> {
    backup_before_first_write(path)?;
    let bytes = nbt::encode::write_named(nbt);
    crate::fs::write_safe(path, &bytes)
}

fn ensure_servers_list<'a>(root: &'a mut CompoundRefMut<'_>) -> anyhow::Result<ListRefMut<'a>> {
    if root.contains_key("servers") {
        let Some(mut list) = root.find_list_of_any_mut("servers") else {
            bail!("servers.dat 'servers' tag exists but is not a list");
        };
        if list.type_id() != TAG_COMPOUND_ID {
            if list.is_empty() {
                list.set_type_id(TAG_COMPOUND_ID);
            } else {
                bail!("servers.dat 'servers' list has unexpected element type {:?}", list.type_id());
            }
        }
        Ok(list)
    } else {
        Ok(root.create_list("servers", TAG_COMPOUND_ID))
    }
}

pub fn list_raw_servers(path: &Path) -> anyhow::Result<Vec<RawServerEntry>> {
    let Some(nbt) = read_servers_nbt(path)? else {
        return Ok(Vec::new());
    };

    let root = nbt.as_compound().context("Unable to read root compound")?;
    let Some(servers) = root.find_list_of_any("servers") else {
        return Ok(Vec::new());
    };

    let mut entries = Vec::with_capacity(servers.len());
    for (nbt_index, item) in servers.iter().enumerate() {
        let Some(server) = item.as_compound() else {
            continue;
        };
        let Some(ip) = server.find_string("ip") else {
            continue;
        };
        let name = server
            .find_string("name")
            .cloned()
            .unwrap_or_else(|| normalize_server_name(""));
        let hidden = server.find_byte("hidden").is_some_and(|v| *v != 0);
        let accept_textures = server.find_byte("acceptTextures").map(|v| *v != 0);
        let icon_base64 = server.find_string("icon").cloned();

        entries.push(RawServerEntry {
            nbt_index,
            name,
            ip: ip.clone(),
            hidden,
            accept_textures,
            icon_base64,
        });
    }

    Ok(entries)
}

pub fn add_server(
    path: &Path,
    name: &str,
    ip: &str,
    accept_textures: Option<bool>,
) -> anyhow::Result<usize> {
    let normalized_ip = format_normalized_server_address(ip).map_err(anyhow::Error::msg)?;
    let normalized_name = normalize_server_name(name);

    let mut nbt = read_servers_nbt(path)?.unwrap_or_default();
    let new_index = {
        let mut root = nbt.as_compound_mut().context("Unable to read root compound")?;
        let mut servers = ensure_servers_list(&mut root)?;
        let index = servers.len();
        let mut entry = servers.create_compound();
        entry.insert_string("name", normalized_name);
        entry.insert_string("ip", normalized_ip);
        if let Some(accept) = accept_textures {
            entry.insert_byte("acceptTextures", i8::from(accept));
        }
        index
    };

    write_servers_nbt_atomic(path, &nbt).context("Failed to write servers.dat")?;
    Ok(new_index)
}

pub fn edit_server(
    path: &Path,
    index: usize,
    name: &str,
    ip: &str,
    accept_textures: Option<bool>,
) -> anyhow::Result<()> {
    let normalized_ip = format_normalized_server_address(ip).map_err(anyhow::Error::msg)?;
    let normalized_name = normalize_server_name(name);

    let Some(mut nbt) = read_servers_nbt(path)? else {
        bail!("servers.dat does not exist or is empty");
    };

    {
        let mut root = nbt.as_compound_mut().context("Unable to read root compound")?;
        let mut servers = ensure_servers_list(&mut root)?;
        let Some(mut entry) = servers.get_compound_mut(index) else {
            bail!("Server index {index} is out of range");
        };

        // Preserve all unknown fields and existing icon/hidden fields!
        entry.insert_string("name", normalized_name);
        entry.insert_string("ip", normalized_ip);
        match accept_textures {
            Some(accept) => entry.insert_byte("acceptTextures", i8::from(accept)),
            None => {
                entry.remove("acceptTextures");
            },
        }
    }

    write_servers_nbt_atomic(path, &nbt).context("Failed to write servers.dat")?;
    Ok(())
}

pub fn delete_server(path: &Path, index: usize) -> anyhow::Result<()> {
    let Some(mut nbt) = read_servers_nbt(path)? else {
        bail!("servers.dat does not exist or is empty");
    };

    {
        let mut root = nbt.as_compound_mut().context("Unable to read root compound")?;
        let mut servers = ensure_servers_list(&mut root)?;
        if !servers.remove_index(index) {
            bail!("Server index {index} is out of range");
        }
    }

    write_servers_nbt_atomic(path, &nbt).context("Failed to write servers.dat")?;
    Ok(())
}

pub fn reorder_servers(path: &Path, from_index: usize, to_index: usize) -> anyhow::Result<bool> {
    let Some(mut nbt) = read_servers_nbt(path)? else {
        bail!("servers.dat does not exist or is empty");
    };

    let moved = {
        let mut root = nbt.as_compound_mut().context("Unable to read root compound")?;
        let mut servers = ensure_servers_list(&mut root)?;
        servers.move_index(from_index, to_index)
    };

    if moved {
        write_servers_nbt_atomic(path, &nbt).context("Failed to write servers.dat")?;
    }

    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge::instance::{DEFAULT_SERVER_NAME, parse_server_address};
    use nbt::TAG_STRING_ID;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pandora_servers_test_{}_{}_{}",
            name,
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_name_handling() {
        assert_eq!(normalize_server_name(""), DEFAULT_SERVER_NAME);
        assert_eq!(normalize_server_name("   \t\n  "), DEFAULT_SERVER_NAME);
        assert_eq!(normalize_server_name("  My SMP  "), "My SMP");
        assert_eq!(DEFAULT_SERVER_NAME, "Minecraft Server");
    }

    #[test]
    fn address_validation() {
        assert_eq!(
            parse_server_address("play.example.com").unwrap(),
            ("play.example.com".to_string(), None)
        );
        assert_eq!(
            parse_server_address("  play.example.com:25565  ").unwrap(),
            ("play.example.com".to_string(), Some(25565))
        );
        assert_eq!(
            parse_server_address("127.0.0.1:25566").unwrap(),
            ("127.0.0.1".to_string(), Some(25566))
        );
        assert_eq!(
            parse_server_address("[::1]").unwrap(),
            ("[::1]".to_string(), None)
        );
        assert_eq!(
            parse_server_address("[2001:db8::1]:25570").unwrap(),
            ("[2001:db8::1]".to_string(), Some(25570))
        );

        assert!(parse_server_address("").is_err());
        assert!(parse_server_address("   ").is_err());
        assert!(parse_server_address("example.com:0").is_err());
        assert!(parse_server_address("example.com:65536").is_err());
        assert!(parse_server_address("example.com:abc").is_err());
        assert!(parse_server_address("example.com:").is_err());
        assert!(parse_server_address(":25565").is_err());
        assert!(parse_server_address("::1").is_err());
        assert!(parse_server_address("[::1").is_err());
        assert!(parse_server_address("[not-ipv6]:25565").is_err());
        assert!(parse_server_address("https://example.com").is_err());
        assert!(parse_server_address("bad host.com").is_err());
    }

    #[test]
    fn nbt_round_trip_preserves_unknown_tags_and_fields() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("servers.dat");

        // Build a servers.dat with unknown root tags and unknown per-server fields + unicode.
        let mut nbt = NBT::new_named("root_custom".to_string());
        {
            let mut root = nbt.as_compound_mut().unwrap();
            root.insert_int("unknownRootInt", 42);
            root.insert_string("unknownRootStr", "hello 🌍".to_string());
            let mut extra_list = root.create_list("unknownRootList", TAG_STRING_ID);
            extra_list.insert_string("alpha".to_string());
            drop(extra_list);

            let mut servers = root.create_list("servers", TAG_COMPOUND_ID);
            let mut s1 = servers.create_compound();
            s1.insert_string("name", "Alpha".to_string());
            s1.insert_string("ip", "alpha.example.com".to_string());
            s1.insert_string("icon", "iVBORw0KGgo=".to_string());
            s1.insert_byte("hidden", 1);
            s1.insert_byte("acceptTextures", 1);
            s1.insert_long("customModField", 123456789012345);
            drop(s1);
            let mut s2 = servers.create_compound();
            s2.insert_string("name", "Beta".to_string());
            s2.insert_string("ip", "[::1]:25565".to_string());
            s2.insert_string("customServerNote", "keep me".to_string());
        }
        let original_bytes = nbt::encode::write_named(&nbt);
        std::fs::write(&path, &original_bytes).unwrap();

        // Edit server 0 and verify backup is created before first write.
        edit_server(&path, 0, "Alpha Renamed", "alpha2.example.com:25566", Some(false)).unwrap();
        let backup = backup_path_for(&path);
        assert!(backup.is_file());
        assert_eq!(std::fs::read(&backup).unwrap(), original_bytes);

        // Reorder and verify unknown tags/fields survived everything.
        assert!(reorder_servers(&path, 0, 1).unwrap());

        let reloaded = read_servers_nbt(&path).unwrap().unwrap();
        assert_eq!(reloaded.root_name, "root_custom");
        let root = reloaded.as_compound().unwrap();
        assert_eq!(root.find_int("unknownRootInt"), Some(&42));
        assert_eq!(root.find_string("unknownRootStr").map(String::as_str), Some("hello 🌍"));
        assert_eq!(
            root.find_list("unknownRootList", TAG_STRING_ID).unwrap().get_string(0).map(String::as_str),
            Some("alpha")
        );

        let servers = root.find_list("servers", TAG_COMPOUND_ID).unwrap();
        assert_eq!(servers.len(), 2);

        let first = servers.get(0).unwrap().as_compound().unwrap();
        assert_eq!(first.find_string("name").map(String::as_str), Some("Beta"));
        assert_eq!(first.find_string("customServerNote").map(String::as_str), Some("keep me"));

        let second = servers.get(1).unwrap().as_compound().unwrap();
        assert_eq!(second.find_string("name").map(String::as_str), Some("Alpha Renamed"));
        assert_eq!(second.find_string("ip").map(String::as_str), Some("alpha2.example.com:25566"));
        assert_eq!(second.find_string("icon").map(String::as_str), Some("iVBORw0KGgo="));
        assert_eq!(second.find_byte("hidden"), Some(&1));
        assert_eq!(second.find_byte("acceptTextures"), Some(&0));
        assert_eq!(second.find_long("customModField"), Some(&123456789012345));

        // Backup must still equal the original bytes after subsequent writes.
        assert_eq!(std::fs::read(&backup).unwrap(), original_bytes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_and_empty_files_can_add_server() {
        let dir = temp_dir("missing_empty");
        let missing = dir.join("missing.dat");
        assert!(read_servers_nbt(&missing).unwrap().is_none());
        let idx = add_server(&missing, "", "  play.example.org  ", None).unwrap();
        assert_eq!(idx, 0);
        let list = list_raw_servers(&missing).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, DEFAULT_SERVER_NAME);
        assert_eq!(list[0].ip, "play.example.org");

        let empty = dir.join("empty.dat");
        std::fs::write(&empty, b"").unwrap();
        assert!(read_servers_nbt(&empty).unwrap().is_none());
        add_server(&empty, "Second", "localhost:25565", Some(true)).unwrap();
        let list2 = list_raw_servers(&empty).unwrap();
        assert_eq!(list2.len(), 1);
        assert_eq!(list2[0].accept_textures, Some(true));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_file_is_never_overwritten() {
        let dir = temp_dir("corrupted");
        let path = dir.join("servers.dat");
        let junk = b"\x09\xff\x01corrupted-not-nbt";
        std::fs::write(&path, junk).unwrap();

        assert!(read_servers_nbt(&path).is_err());
        assert!(add_server(&path, "Test", "example.com", None).is_err());
        assert!(delete_server(&path, 0).is_err());
        assert!(reorder_servers(&path, 0, 1).is_err());

        // Original corrupted bytes must be preserved untouched.
        assert_eq!(std::fs::read(&path).unwrap(), junk);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
