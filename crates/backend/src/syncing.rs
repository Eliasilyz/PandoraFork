use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use bridge::{
    message::{SyncInstanceStatus, SyncReport, SyncState, SyncTargetState},
    safe_path::SafePath,
};
use indexmap::IndexMap;
use nbt::{CompoundRef, CompoundRefMut, ListRef, ListRefMut, NBTRef, NBT, TAG_COMPOUND_ID, TAG_END_ID};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use relative_path::PathExt;
use schema::backend_config::{OptionsSyncConfig, SyncTargets};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{BackendStateInstances, directories::LauncherDirectories};

/// Process-wide mutex ensuring concurrent sync triggers (startup, launch, exit,
/// UI edits, manual "Sync all now") never race on the central shared store.
static SYNC_MUTEX: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

/// Maximum number of rolling backups kept per file in `.pandora-sync-backups/`.
pub const MAX_BACKUPS_PER_FILE: usize = 5;

/// Machine-specific `options.txt` keys that are excluded from syncing by default.
/// Users can explicitly opt any of these in via `options_sync.included_keys`.
pub const DEFAULT_EXCLUDED_OPTION_KEYS: &[&str] = &[
    "overrideWidth",
    "overrideHeight",
    "fullscreen",
    "fullscreenResolution",
    "guiScale",
    "lang",
    "lastServer",
    "soundDevice",
    "enableVsync",
    "maxFps",
    "graphicsMode",
    "monitor",
    "version",
    "telemetryOptInExtra",
    "joinedFirstServer",
    "skipMultiplayerWarning",
    "skipRealms32bitWarning",
    "tutorialStep",
    "onboardAccessibility",
];

/// Special structured-merge files managed by copying/merging rather than symlinking.
pub fn is_merge_file(target: &str) -> bool {
    matches!(target, "options.txt" | "servers.dat" | "command_history.txt")
}

/// Returns whether a single `options.txt` key should be synced under `config`.
pub fn should_sync_option_key(key: &str, config: &OptionsSyncConfig) -> bool {
    if config.excluded_keys.contains(key) {
        return false;
    }
    if config.included_keys.contains(key) {
        return true;
    }
    !DEFAULT_EXCLUDED_OPTION_KEYS.contains(&key)
}

#[derive(Clone, Debug)]
pub struct SyncInstanceRef {
    pub name: Arc<str>,
    pub dot_minecraft: Arc<Path>,
    pub disable_file_syncing: bool,
    pub override_options: bool,
    pub override_servers: bool,
    pub is_running: bool,
}

impl SyncInstanceRef {
    fn from_instances(instances: &mut BackendStateInstances) -> Vec<Self> {
        instances
            .instances
            .iter_mut()
            .map(|instance| {
                let cfg = instance.configuration.get();
                Self {
                    name: instance.name.as_str().into(),
                    dot_minecraft: instance.dot_minecraft_path.clone(),
                    disable_file_syncing: cfg.disable_file_syncing,
                    override_options: cfg.sync_overrides.override_options,
                    override_servers: cfg.sync_overrides.override_servers,
                    is_running: !instance.processes.is_empty()
                        || !instance.closing_processes.is_empty(),
                }
            })
            .collect()
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn file_mtime_millis(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn instance_state_dir(synced_dir: &Path, instance: &SyncInstanceRef) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(instance.dot_minecraft.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let short_hex = hex::encode(&digest[..8]);
    synced_dir.join("state").join("instances").join(short_hex)
}

fn tombstones_path(synced_dir: &Path) -> PathBuf {
    synced_dir.join("state").join("servers_tombstones.json")
}

fn format_io_error(op: &str, path: &Path, err: &std::io::Error) -> String {
    let os_code = err
        .raw_os_error()
        .map(|c| format!(" (OS error {})", c))
        .unwrap_or_default();
    format!("{} failed for '{}': {}{}", op, path.display(), err, os_code)
}

// ---------------------------------------------------------------------------
// Rolling Backup Helper
// ---------------------------------------------------------------------------

fn backup_dir_for(path: &Path) -> PathBuf {
    path.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".pandora-sync-backups")
}

/// Copies `path` into `<parent>/.pandora-sync-backups/<name>.<ts>.<seq>.bak`
/// before modification and prunes old backups beyond `MAX_BACKUPS_PER_FILE`.
/// Returns `Ok(None)` if `path` does not exist or is empty.
pub fn backup_file_rolling(path: &Path) -> std::io::Result<Option<PathBuf>> {
    let Ok(meta) = path.metadata() else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() == 0 {
        return Ok(None);
    }

    let dir = backup_dir_for(path);
    std::fs::create_dir_all(&dir)?;

    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());

    let ts = now_millis();
    let mut seq = 0u32;
    let backup_path = loop {
        let candidate = dir.join(format!("{}.{}.{}.bak", file_name, ts, seq));
        if !candidate.exists() {
            break candidate;
        }
        seq += 1;
    };

    let bytes = std::fs::read(path)?;
    crate::fs::write_safe(&backup_path, &bytes)?;

    // Prune older backups for this same filename
    let prefix = format!("{}.", file_name);
    let mut matches: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|s| s.starts_with(&prefix) && s.ends_with(".bak"))
        })
        .collect();

    if matches.len() > MAX_BACKUPS_PER_FILE {
        // Filenames contain zero-padded-ish epoch ms + seq; sort by mtime then name.
        matches.sort_by_key(|p| {
            let mtime = std::fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            (mtime, p.file_name().map(|n| n.to_os_string()).unwrap_or_default())
        });
        let remove_count = matches.len() - MAX_BACKUPS_PER_FILE;
        for old in matches.into_iter().take(remove_count) {
            if let Err(err) = std::fs::remove_file(&old) {
                log::warn!("Failed to prune old sync backup '{}': {}", old.display(), err);
            }
        }
    }

    Ok(Some(backup_path))
}

fn backup_and_write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<Option<PathBuf>> {
    if bytes.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "refusing to write empty synced file",
        ));
    }
    if let Ok(existing) = std::fs::read(path) {
        if existing == bytes {
            return Ok(None);
        }
    }
    let backup = backup_file_rolling(path)?;
    crate::fs::write_safe(path, bytes)?;
    Ok(backup)
}

/// Checks if a file is currently a symlink or hardlink pointing into `synced_dir`,
/// and if so materializes it into an independent real file without losing data.
fn migrate_link_to_real_file(
    target: &Path,
    central: &Path,
    synced_dir: &Path,
    instance_name: &str,
    file_target: &str,
) -> Result<bool, String> {
    let is_symlink = linking::is_file_symlink(target);
    let is_hardlink = !is_symlink
        && central.is_file()
        && target.is_file()
        && matches!(
            (
                crate::fs::FileMetadata::new(central),
                crate::fs::FileMetadata::new(target)
            ),
            (Ok(a), Ok(b)) if a.is_same(&b)
        );

    if !is_symlink && !is_hardlink {
        return Ok(false);
    }

    if is_symlink {
        let link_target = linking::read_target(target);
        let points_into_synced = link_target
            .as_ref()
            .is_some_and(|t| linking::path_is_under(t, synced_dir));
        let is_broken = link_target.as_ref().is_none_or(|t| !t.exists());

        if !points_into_synced && !is_broken {
            // User-owned custom symlink — do NOT touch!
            return Ok(false);
        }

        // Read existing bytes from target or central before unlinking.
        let data = std::fs::read(target)
            .ok()
            .filter(|b| !b.is_empty())
            .or_else(|| std::fs::read(central).ok().filter(|b| !b.is_empty()));

        linking::unlink_file_link(target)
            .map_err(|e| format_io_error("unlink legacy file symlink", target, &e))?;

        if let Some(bytes) = data {
            crate::fs::write_safe(target, &bytes)
                .map_err(|e| format_io_error("materialize migrated file", target, &e))?;
        }

        log::info!(
            "Migrated legacy symlink '{}' in '{}' to an independent managed file",
            file_target,
            instance_name
        );
        return Ok(true);
    }

    // Hard link: writing a fresh temp file and renaming over `target` atomically
    // breaks the hard link while keeping `central` completely intact.
    let bytes = std::fs::read(target)
        .map_err(|e| format_io_error("read legacy hardlinked file", target, &e))?;
    if !bytes.is_empty() {
        crate::fs::write_safe(target, &bytes)
            .map_err(|e| format_io_error("materialize migrated hardlinked file", target, &e))?;
    }
    log::info!(
        "Migrated legacy hard link '{}' in '{}' to an independent managed file",
        file_target,
        instance_name
    );
    Ok(true)
}

fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn files_have_same_bytes(a: &Path, b: &Path) -> bool {
    let Ok(bytes_a) = std::fs::read(a) else {
        return false;
    };
    let Ok(bytes_b) = std::fs::read(b) else {
        return false;
    };
    bytes_a == bytes_b
}

// ---------------------------------------------------------------------------
// Per-Setting options.txt Parsing & Merging
// ---------------------------------------------------------------------------

/// Parsed `options.txt` preserving line order, comments, blank lines, and unknown keys.
#[derive(Debug, Clone, Default)]
pub struct ParsedOptions {
    pub values: IndexMap<String, String>,
    pub raw_lines: Vec<OptionLine>,
}

#[derive(Debug, Clone)]
pub enum OptionLine {
    Entry { key: String },
    Other(String),
}

impl ParsedOptions {
    pub fn parse(text: &str) -> Self {
        let mut values = IndexMap::new();
        let mut raw_lines = Vec::new();
        let mut seen = BTreeSet::new();

        for raw in text.lines() {
            let line = raw.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                raw_lines.push(OptionLine::Other(line.to_string()));
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.to_string();
                let val = v.to_string();
                values.insert(key.clone(), val);
                if seen.insert(key.clone()) {
                    raw_lines.push(OptionLine::Entry { key });
                }
            } else {
                raw_lines.push(OptionLine::Other(line.to_string()));
            }
        }

        Self { values, raw_lines }
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        let mut written = BTreeSet::new();

        for line in &self.raw_lines {
            match line {
                OptionLine::Entry { key } => {
                    if let Some(val) = self.values.get(key) {
                        out.push_str(key);
                        out.push(':');
                        out.push_str(val);
                        out.push('\n');
                        written.insert(key.as_str());
                    }
                }
                OptionLine::Other(text) => {
                    out.push_str(text);
                    out.push('\n');
                }
            }
        }

        for (key, val) in &self.values {
            if !written.contains(key.as_str()) {
                out.push_str(key);
                out.push(':');
                out.push_str(val);
                out.push('\n');
            }
        }

        out
    }

    pub fn set(&mut self, key: String, value: String) {
        if !self.values.contains_key(&key) {
            self.raw_lines.push(OptionLine::Entry { key: key.clone() });
        }
        self.values.insert(key, value);
    }

    pub fn synced_subset(&self, config: &OptionsSyncConfig) -> BTreeMap<String, String> {
        self.values
            .iter()
            .filter(|(k, _)| should_sync_option_key(k, config))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

fn read_options_file(path: &Path) -> Result<Option<ParsedOptions>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format_io_error("read options.txt", path, &e))?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    let parsed = ParsedOptions::parse(&text);
    if parsed.values.is_empty() {
        return Err(format!(
            "options.txt '{}' contains no valid key:value settings",
            path.display()
        ));
    }
    Ok(Some(parsed))
}

/// Returns true if an instance's `options.txt` looks like Minecraft reset it to a tiny stub.
fn looks_like_reset_options(current: &ParsedOptions, base: &ParsedOptions, config: &OptionsSyncConfig) -> bool {
    let base_synced = base.synced_subset(config).len();
    let curr_synced = current.synced_subset(config).len();
    base_synced >= 10 && curr_synced * 2 < base_synced
}

fn sync_options_across_instances(
    synced_dir: &Path,
    instances: &[SyncInstanceRef],
    options_sync: &OptionsSyncConfig,
    report: &mut SyncReport,
) {
    let central_path = synced_dir.join("options.txt");
    let legacy_fallback = synced_dir.join("fallback_options.txt");

    // Migrate legacy fallback_options.txt if present and central doesn't exist
    if !is_non_empty_file(&central_path) && is_non_empty_file(&legacy_fallback) {
        if let Ok(Some(parsed)) = read_options_file(&legacy_fallback) {
            let bytes = parsed.serialize();
            if let Ok(_) = backup_and_write_atomic(&central_path, bytes.as_bytes()) {
                log::info!(
                    "Migrated legacy '{}' to central '{}'",
                    legacy_fallback.display(),
                    central_path.display()
                );
            }
        }
    }

    // Load central options (if present)
    let mut central = match read_options_file(&central_path) {
        Ok(opt) => opt.unwrap_or_default(),
        Err(err) => {
            log::error!("Sync error reading central options.txt: {}", err);
            report.errors.push(format!("options.txt (central): {}", err).into());
            return;
        }
    };
    let central_existed = !central.values.is_empty();

    // First migrate any legacy symlinks/hardlinks on stopped, non-overriding instances
    for inst in instances {
        if inst.disable_file_syncing || inst.override_options || inst.is_running {
            continue;
        }
        let path = inst.dot_minecraft.join("options.txt");
        if let Err(err) = migrate_link_to_real_file(
            &path,
            &central_path,
            synced_dir,
            &inst.name,
            "options.txt",
        ) {
            log::error!("Sync migration error for '{}' / options.txt: {}", inst.name, err);
            report
                .errors
                .push(format!("{} / 'options.txt': {}", inst.name, err).into());
        }
    }

    // Collect candidate edits from all eligible instances (ordered by mtime ascending
    // so the newest modification wins on simultaneous conflicts).
    struct InstOptionData<'a> {
        inst: &'a SyncInstanceRef,
        path: PathBuf,
        base_path: PathBuf,
        mtime: u64,
        current: Option<ParsedOptions>,
        base: Option<ParsedOptions>,
        is_reset: bool,
    }

    let mut items: Vec<InstOptionData<'_>> = Vec::new();
    for inst in instances {
        if inst.disable_file_syncing || inst.override_options {
            continue;
        }
        if inst.is_running {
            report
                .skipped_running
                .push(format!("{} (options.txt)", inst.name).into());
            continue;
        }
        let path = inst.dot_minecraft.join("options.txt");
        if path.is_dir() && !linking::is_file_symlink(&path) {
            let msg = format!("{} / 'options.txt': a folder exists where a file is expected", inst.name);
            log::warn!("Sync conflict: {}", msg);
            report.skipped_conflicts.push(msg.into());
            continue;
        }
        let current = match read_options_file(&path) {
            Ok(opt) => opt,
            Err(err) => {
                log::error!("Sync error for '{}' / options.txt: {}", inst.name, err);
                report
                    .errors
                    .push(format!("{} / 'options.txt': {}", inst.name, err).into());
                continue;
            }
        };
        let base_path = instance_state_dir(synced_dir, inst).join("options.txt.base");
        let base = read_options_file(&base_path).ok().flatten();
        let mtime = file_mtime_millis(&path);
        let is_reset = match (&current, &base) {
            (Some(c), Some(b)) => looks_like_reset_options(c, b, options_sync),
            _ => false,
        };
        if is_reset {
            log::warn!(
                "Detected possible options.txt reset in '{}' (lost >50% of synced keys); will NOT propagate defaults back to shared store",
                inst.name
            );
        }
        items.push(InstOptionData {
            inst,
            path,
            base_path,
            mtime,
            current,
            base,
            is_reset,
        });
    }

    items.sort_by_key(|i| (i.mtime, i.inst.name.to_ascii_lowercase()));

    // Merge changes from each instance into central
    let mut central_changed = false;
    let mut seen_key_winners: HashMap<String, (u64, String)> = HashMap::new();

    for item in &items {
        let Some(ref current) = item.current else {
            continue;
        };
        if item.is_reset {
            continue;
        }

        for (key, val) in &current.values {
            if !should_sync_option_key(key, options_sync) {
                continue;
            }

            let base_val = item.base.as_ref().and_then(|b| b.values.get(key));
            let changed_since_base = match base_val {
                Some(bv) => bv != val,
                None => true,
            };

            if !central_existed {
                // First-time adoption: newer instance wins
                let should_take = seen_key_winners
                    .get(key)
                    .is_none_or(|(prev_t, _)| item.mtime >= *prev_t);
                if should_take {
                    if central.values.get(key) != Some(val) {
                        central.set(key.clone(), val.clone());
                        central_changed = true;
                    }
                    seen_key_winners.insert(key.clone(), (item.mtime, val.clone()));
                }
            } else if changed_since_base && item.base.is_some() {
                // Instance explicitly modified or added this key since its last sync baseline
                let should_take = seen_key_winners
                    .get(key)
                    .is_none_or(|(prev_t, _)| item.mtime >= *prev_t);
                if should_take {
                    if central.values.get(key) != Some(val) {
                        log::info!(
                            "options.txt sync: '{}' updated '{}' -> '{}' (from '{}')",
                            item.inst.name,
                            key,
                            val,
                            item.path.display()
                        );
                        central.set(key.clone(), val.clone());
                        central_changed = true;
                    }
                    seen_key_winners.insert(key.clone(), (item.mtime, val.clone()));
                }
            } else if !central.values.contains_key(key) {
                // Key is unknown to central (e.g., mod-added key discovered in one instance)
                log::info!(
                    "options.txt sync: adopted new key '{}' from '{}'",
                    key,
                    item.inst.name
                );
                central.set(key.clone(), val.clone());
                central_changed = true;
                seen_key_winners.insert(key.clone(), (item.mtime, val.clone()));
            }
        }
    }

    if central.values.is_empty() {
        log::debug!("options.txt sync: no central or instance options found yet");
        return;
    }

    // Write updated central store atomically (with backup)
    if central_changed || !central_path.exists() {
        let serialized = central.serialize();
        match backup_and_write_atomic(&central_path, serialized.as_bytes()) {
            Ok(Some(backup)) => {
                report.backed_up_files.push(
                    format!(
                        "central / 'options.txt' -> {}",
                        backup.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                );
            }
            Ok(None) => {}
            Err(err) => {
                let msg = format_io_error("write central options.txt", &central_path, &err);
                log::error!("Sync error: {}", msg);
                report.errors.push(msg.into());
                return;
            }
        }
    }

    // Propagate merged synced keys back to every eligible instance,
    // preserving each instance's excluded/machine-specific keys!
    for item in &items {
        let mut target_opts = item.current.clone().unwrap_or_default();
        let mut inst_changed = false;

        for (key, val) in &central.values {
            if !should_sync_option_key(key, options_sync) {
                continue;
            }
            if target_opts.values.get(key) != Some(val) {
                target_opts.set(key.clone(), val.clone());
                inst_changed = true;
            }
        }

        if inst_changed {
            let serialized = target_opts.serialize();
            match backup_and_write_atomic(&item.path, serialized.as_bytes()) {
                Ok(backup) => {
                    if let Some(b) = backup {
                        report.backed_up_files.push(
                            format!(
                                "{} / 'options.txt' -> {}",
                                item.inst.name,
                                b.file_name().unwrap_or_default().to_string_lossy()
                            )
                            .into(),
                        );
                    }
                    report.merged_options += 1;
                    report.synced_files += 1;
                    log::info!(
                        "options.txt sync: propagated merged settings to '{}'",
                        item.inst.name
                    );
                }
                Err(err) => {
                    let msg = format_io_error("write options.txt", &item.path, &err);
                    log::error!("Sync error for '{}': {}", item.inst.name, msg);
                    report
                        .errors
                        .push(format!("{} / 'options.txt': {}", item.inst.name, msg).into());
                    continue;
                }
            }
        }

        // Persist updated baseline snapshot for future 3-way merges
        let base_bytes = target_opts.serialize();
        if let Err(err) = crate::fs::write_safe(&item.base_path, base_bytes.as_bytes()) {
            log::warn!(
                "Failed to write options.txt baseline for '{}': {}",
                item.inst.name,
                err
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Bi-directional servers.dat NBT Merging (with Deletion Tombstones)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
struct ServerTombstones {
    /// normalized server address -> unix timestamp (ms) of deletion
    deleted: BTreeMap<String, u64>,
}

fn load_tombstones(synced_dir: &Path) -> ServerTombstones {
    let path = tombstones_path(synced_dir);
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_tombstones(synced_dir: &Path, tombstones: &ServerTombstones) {
    let path = tombstones_path(synced_dir);
    if let Ok(bytes) = serde_json::to_vec_pretty(tombstones) {
        if let Err(err) = crate::fs::write_safe(&path, &bytes) {
            log::warn!("Failed to persist servers.dat tombstones: {}", err);
        }
    }
}

fn normalize_server_key(ip: &str) -> String {
    ip.trim().to_ascii_lowercase()
}

fn extract_server_map(nbt: &NBT) -> IndexMap<String, (String, NBT)> {
    let mut map = IndexMap::new();
    let Some(root) = nbt.as_compound() else {
        return map;
    };
    let Some(servers) = root.find_list_of_any("servers") else {
        return map;
    };
    for item in servers.iter() {
        let Some(comp) = item.as_compound() else {
            continue;
        };
        let Some(ip) = comp.find_string("ip") else {
            continue;
        };
        let key = normalize_server_key(ip);
        if key.is_empty() {
            continue;
        }
        map.insert(key, (ip.clone(), comp.clone_nbt()));
    }
    map
}

fn copy_list_into(src: ListRef<'_>, mut dst: ListRefMut<'_>) {
    for child in src.iter() {
        match child {
            NBTRef::Byte(v) => dst.insert_byte(*v),
            NBTRef::Short(v) => dst.insert_short(*v),
            NBTRef::Int(v) => dst.insert_int(*v),
            NBTRef::Long(v) => dst.insert_long(*v),
            NBTRef::Float(v) => dst.insert_float(*v),
            NBTRef::Double(v) => dst.insert_double(*v),
            NBTRef::ByteArray(v) => dst.insert_byte_array(v.clone()),
            NBTRef::String(v) => dst.insert_string(v.clone()),
            NBTRef::List(v) => {
                let elem_type = v.iter().next().map(|c| c.tag_type()).unwrap_or(TAG_END_ID);
                copy_list_into(v, dst.create_list(elem_type));
            }
            NBTRef::Compound(v) => copy_compound_into(v, dst.create_compound()),
            NBTRef::IntArray(v) => dst.insert_int_array(v.clone()),
            NBTRef::LongArray(v) => dst.insert_long_array(v.clone()),
        }
    }
}

fn copy_compound_into(src: CompoundRef<'_>, mut dst: CompoundRefMut<'_>) {
    for (k, v) in src.entries() {
        match v {
            NBTRef::Byte(x) => dst.insert_byte(k, *x),
            NBTRef::Short(x) => dst.insert_short(k, *x),
            NBTRef::Int(x) => dst.insert_int(k, *x),
            NBTRef::Long(x) => dst.insert_long(k, *x),
            NBTRef::Float(x) => dst.insert_float(k, *x),
            NBTRef::Double(x) => dst.insert_double(k, *x),
            NBTRef::ByteArray(x) => dst.insert_byte_array(k, x.clone()),
            NBTRef::String(x) => dst.insert_string(k, x.clone()),
            NBTRef::List(x) => {
                let elem_type = x.iter().next().map(|c| c.tag_type()).unwrap_or(TAG_END_ID);
                copy_list_into(x, dst.create_list(k, elem_type));
            }
            NBTRef::Compound(x) => copy_compound_into(x, dst.create_compound(k)),
            NBTRef::IntArray(x) => dst.insert_int_array(k, x.clone()),
            NBTRef::LongArray(x) => dst.insert_long_array(k, x.clone()),
        }
    }
}

fn build_servers_nbt(template: Option<&NBT>, ordered: &IndexMap<String, (String, NBT)>) -> NBT {
    let mut nbt = match template {
        Some(t) => NBT::new_named(t.root_name.clone()),
        None => NBT::default(),
    };

    if let Some(mut root) = nbt.as_compound_mut() {
        // Copy all unknown/extra root tags without calling `remove("servers")`,
        // because decoded `NBT` trees can store a non-root child at slab index 0.
        if let Some(tpl) = template.and_then(|t| t.as_compound()) {
            for (k, v) in tpl.entries() {
                if k == "servers" {
                    continue;
                }
                match v {
                    NBTRef::Byte(x) => root.insert_byte(k, *x),
                    NBTRef::Short(x) => root.insert_short(k, *x),
                    NBTRef::Int(x) => root.insert_int(k, *x),
                    NBTRef::Long(x) => root.insert_long(k, *x),
                    NBTRef::Float(x) => root.insert_float(k, *x),
                    NBTRef::Double(x) => root.insert_double(k, *x),
                    NBTRef::ByteArray(x) => root.insert_byte_array(k, x.clone()),
                    NBTRef::String(x) => root.insert_string(k, x.clone()),
                    NBTRef::List(x) => {
                        let elem_type = x.iter().next().map(|c| c.tag_type()).unwrap_or(TAG_END_ID);
                        copy_list_into(x, root.create_list(k, elem_type));
                    }
                    NBTRef::Compound(x) => copy_compound_into(x, root.create_compound(k)),
                    NBTRef::IntArray(x) => root.insert_int_array(k, x.clone()),
                    NBTRef::LongArray(x) => root.insert_long_array(k, x.clone()),
                }
            }
        }
        let mut list = root.create_list("servers", TAG_COMPOUND_ID);
        for (_, (_, comp_nbt)) in ordered {
            if let Some(src) = comp_nbt.as_compound() {
                copy_compound_into(src, list.create_compound());
            }
        }
    }

    nbt
}

fn server_compounds_equal(a: &NBT, b: &NBT) -> bool {
    a == b
}

fn servers_maps_equal(
    a: &IndexMap<String, (String, NBT)>,
    b: &IndexMap<String, (String, NBT)>,
) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|((ka, (_, ca)), (kb, (_, cb)))| {
        ka == kb && server_compounds_equal(ca, cb)
    })
}

fn sync_servers_across_instances(
    synced_dir: &Path,
    instances: &[SyncInstanceRef],
    priority_instance: Option<&Path>,
    report: &mut SyncReport,
) {
    let central_path = synced_dir.join("servers.dat");
    let mut tombstones = load_tombstones(synced_dir);
    let mut tombstones_changed = false;

    let central_nbt = match crate::servers::read_servers_nbt(&central_path) {
        Ok(opt) => opt,
        Err(err) => {
            log::error!("Sync error reading central servers.dat: {}", err);
            report
                .errors
                .push(format!("servers.dat (central): {}", err).into());
            return;
        }
    };
    let mut central_map = central_nbt
        .as_ref()
        .map(extract_server_map)
        .unwrap_or_default();
    let central_existed = central_nbt.is_some();

    // Migrate legacy symlinks/hardlinks before merging
    for inst in instances {
        if inst.disable_file_syncing || inst.override_servers || inst.is_running {
            continue;
        }
        let path = inst.dot_minecraft.join("servers.dat");
        if let Err(err) = migrate_link_to_real_file(
            &path,
            &central_path,
            synced_dir,
            &inst.name,
            "servers.dat",
        ) {
            log::error!("Sync migration error for '{}' / servers.dat: {}", inst.name, err);
            report
                .errors
                .push(format!("{} / 'servers.dat': {}", inst.name, err).into());
        }
    }

    struct InstServerData<'a> {
        inst: &'a SyncInstanceRef,
        path: PathBuf,
        base_path: PathBuf,
        mtime: u64,
        is_priority: bool,
        nbt: Option<NBT>,
        current_map: IndexMap<String, (String, NBT)>,
        base_map: Option<IndexMap<String, (String, NBT)>>,
    }

    let mut items: Vec<InstServerData<'_>> = Vec::new();
    for inst in instances {
        if inst.disable_file_syncing || inst.override_servers {
            continue;
        }
        if inst.is_running {
            report
                .skipped_running
                .push(format!("{} (servers.dat)", inst.name).into());
            continue;
        }
        let path = inst.dot_minecraft.join("servers.dat");
        if path.is_dir() && !linking::is_file_symlink(&path) {
            let msg = format!("{} / 'servers.dat': a folder exists where a file is expected", inst.name);
            log::warn!("Sync conflict: {}", msg);
            report.skipped_conflicts.push(msg.into());
            continue;
        }

        let nbt = match crate::servers::read_servers_nbt(&path) {
            Ok(opt) => opt,
            Err(err) => {
                log::error!("Corrupted servers.dat in '{}': {}", inst.name, err);
                report
                    .errors
                    .push(format!("{} / 'servers.dat': {} (left untouched)", inst.name, err).into());
                continue;
            }
        };
        let current_map = nbt.as_ref().map(extract_server_map).unwrap_or_default();
        let base_path = instance_state_dir(synced_dir, inst).join("servers.dat.base");
        let base_map = crate::servers::read_servers_nbt(&base_path)
            .ok()
            .flatten()
            .map(|b| extract_server_map(&b));
        let mtime = file_mtime_millis(&path);
        let is_priority = priority_instance.is_some_and(|p| p == inst.dot_minecraft.as_ref());

        items.push(InstServerData {
            inst,
            path,
            base_path,
            mtime,
            is_priority,
            nbt,
            current_map,
            base_map,
        });
    }

    // Order by mtime ascending, with explicit launcher-edit priority instance last (wins ties)
    items.sort_by_key(|i| (i.is_priority, i.mtime, i.inst.name.to_ascii_lowercase()));

    let mut central_changed = false;
    let now = now_millis();

    for item in &items {
        // 1. Detect deletions: server was in instance baseline but removed from current servers.dat
        if let Some(ref base) = item.base_map {
            for key in base.keys() {
                if !item.current_map.contains_key(key) {
                    if central_map.shift_remove(key).is_some() {
                        central_changed = true;
                        log::info!(
                            "servers.dat sync: '{}' removed server '{}' — propagating deletion",
                            item.inst.name,
                            key
                        );
                    }
                    tombstones.deleted.insert(key.clone(), now);
                    tombstones_changed = true;
                }
            }
        }

        // 2. Detect additions and edits
        for (key, (orig_ip, comp)) in &item.current_map {
            let base_comp = item.base_map.as_ref().and_then(|b| b.get(key).map(|(_, c)| c));
            let is_new_in_inst = item.base_map.is_some() && base_comp.is_none();
            let is_modified_in_inst =
                base_comp.is_some_and(|bc| !server_compounds_equal(bc, comp));

            // Respect tombstones unless the instance explicitly re-added the server
            if let Some(&deleted_at) = tombstones.deleted.get(key) {
                if is_new_in_inst || (item.is_priority && item.current_map.contains_key(key)) {
                    tombstones.deleted.remove(key);
                    tombstones_changed = true;
                    log::info!(
                        "servers.dat sync: '{}' re-added server '{}' — clearing deletion tombstone",
                        item.inst.name,
                        key
                    );
                } else if item.mtime <= deleted_at {
                    continue;
                }
            }

            if let Some((_, existing_comp)) = central_map.get(key) {
                if (!central_existed || is_modified_in_inst || item.is_priority)
                    && !server_compounds_equal(existing_comp, comp)
                {
                    central_map.insert(key.clone(), (orig_ip.clone(), comp.clone()));
                    central_changed = true;
                    log::info!(
                        "servers.dat sync: '{}' updated server '{}'",
                        item.inst.name,
                        key
                    );
                }
            } else {
                central_map.insert(key.clone(), (orig_ip.clone(), comp.clone()));
                central_changed = true;
                log::info!(
                    "servers.dat sync: '{}' added server '{}'",
                    item.inst.name,
                    key
                );
            }
        }

        // 3. If this is the priority instance (launcher UI reorder), adopt its exact ordering
        if item.is_priority && !item.current_map.is_empty() {
            let mut reordered = IndexMap::new();
            for (k, v) in &item.current_map {
                if central_map.contains_key(k) {
                    reordered.insert(k.clone(), central_map.get(k).cloned().unwrap_or_else(|| v.clone()));
                }
            }
            for (k, v) in central_map.drain(..) {
                reordered.entry(k).or_insert(v);
            }
            central_map = reordered;
            central_changed = true;
        }
    }

    if tombstones_changed {
        save_tombstones(synced_dir, &tombstones);
    }

    // Don't create an empty central file if nobody has any servers yet
    if central_map.is_empty() && !central_existed {
        return;
    }

    let merged_nbt = build_servers_nbt(central_nbt.as_ref(), &central_map);
    let merged_bytes = nbt::encode::write_named(&merged_nbt);

    if central_changed || !central_path.exists() {
        match backup_and_write_atomic(&central_path, &merged_bytes) {
            Ok(Some(backup)) => {
                report.backed_up_files.push(
                    format!(
                        "central / 'servers.dat' -> {}",
                        backup.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                );
            }
            Ok(None) => {}
            Err(err) => {
                let msg = format_io_error("write central servers.dat", &central_path, &err);
                log::error!("Sync error: {}", msg);
                report.errors.push(msg.into());
                return;
            }
        }
    }

    // Propagate merged servers back to every eligible instance
    for item in &items {
        if !servers_maps_equal(&item.current_map, &central_map) || item.nbt.is_none() {
            let inst_nbt = build_servers_nbt(item.nbt.as_ref().or(central_nbt.as_ref()), &central_map);
            let inst_bytes = nbt::encode::write_named(&inst_nbt);
            match backup_and_write_atomic(&item.path, &inst_bytes) {
                Ok(backup) => {
                    if let Some(b) = backup {
                        report.backed_up_files.push(
                            format!(
                                "{} / 'servers.dat' -> {}",
                                item.inst.name,
                                b.file_name().unwrap_or_default().to_string_lossy()
                            )
                            .into(),
                        );
                    }
                    report.merged_servers += 1;
                    report.synced_files += 1;
                    log::info!(
                        "servers.dat sync: propagated {} server(s) to '{}'",
                        central_map.len(),
                        item.inst.name
                    );
                }
                Err(err) => {
                    let msg = format_io_error("write servers.dat", &item.path, &err);
                    log::error!("Sync error for '{}': {}", item.inst.name, msg);
                    report
                        .errors
                        .push(format!("{} / 'servers.dat': {}", item.inst.name, msg).into());
                    continue;
                }
            }
        }

        // Persist updated baseline snapshot
        if let Err(err) = crate::fs::write_safe(&item.base_path, &merged_bytes) {
            log::warn!(
                "Failed to write servers.dat baseline for '{}': {}",
                item.inst.name,
                err
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Line-level command_history.txt Merging
// ---------------------------------------------------------------------------

fn sync_command_history_across_instances(
    synced_dir: &Path,
    instances: &[SyncInstanceRef],
    report: &mut SyncReport,
) {
    let central_path = synced_dir.join("command_history.txt");

    // Migrate legacy links
    for inst in instances {
        if inst.disable_file_syncing || inst.is_running {
            continue;
        }
        let path = inst.dot_minecraft.join("command_history.txt");
        if let Err(err) = migrate_link_to_real_file(
            &path,
            &central_path,
            synced_dir,
            &inst.name,
            "command_history.txt",
        ) {
            log::error!("Sync migration error for '{}' / command_history.txt: {}", inst.name, err);
            report
                .errors
                .push(format!("{} / 'command_history.txt': {}", inst.name, err).into());
        }
    }

    let mut ordered_lines: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    if let Ok(text) = std::fs::read_to_string(&central_path) {
        for line in text.lines() {
            let trimmed = line.trim_end_matches('\r');
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                ordered_lines.push(trimmed.to_string());
            }
        }
    }

    let mut eligible: Vec<(&SyncInstanceRef, PathBuf, u64)> = Vec::new();
    for inst in instances {
        if inst.disable_file_syncing {
            continue;
        }
        if inst.is_running {
            continue;
        }
        let path = inst.dot_minecraft.join("command_history.txt");
        let mtime = file_mtime_millis(&path);
        eligible.push((inst, path, mtime));
    }
    eligible.sort_by_key(|(_, _, t)| *t);

    for (_, path, _) in &eligible {
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                let trimmed = line.trim_end_matches('\r');
                if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                    ordered_lines.push(trimmed.to_string());
                }
            }
        }
    }

    if ordered_lines.is_empty() {
        return;
    }

    // Keep last 500 unique commands
    if ordered_lines.len() > 500 {
        let start = ordered_lines.len() - 500;
        ordered_lines = ordered_lines.split_off(start);
    }

    let merged = format!("{}\n", ordered_lines.join("\n"));
    if let Err(err) = backup_and_write_atomic(&central_path, merged.as_bytes()) {
        let msg = format_io_error("write central command_history.txt", &central_path, &err);
        log::error!("Sync error: {}", msg);
        report.errors.push(msg.into());
        return;
    }

    for (inst, path, _) in &eligible {
        match backup_and_write_atomic(path, merged.as_bytes()) {
            Ok(Some(b)) => {
                report.synced_files += 1;
                report.backed_up_files.push(
                    format!(
                        "{} / 'command_history.txt' -> {}",
                        inst.name,
                        b.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                );
            }
            Ok(None) => {}
            Err(err) => {
                let msg = format_io_error("write command_history.txt", path, &err);
                log::error!("Sync error for '{}': {}", inst.name, msg);
                report
                    .errors
                    .push(format!("{} / 'command_history.txt': {}", inst.name, msg).into());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Copy-based file sync (hotbar.nbt and custom files)
// ---------------------------------------------------------------------------

fn validate_file_for_sync(file_target: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("file is empty".to_string());
    }
    if file_target == "hotbar.nbt" {
        let mut slice = bytes;
        nbt::decode::read_named(&mut slice)
            .map_err(|e| format!("hotbar.nbt contains invalid NBT data: {}", e))?;
    }
    Ok(())
}

fn sync_copy_file_across_instances(
    synced_dir: &Path,
    file_target: &str,
    safe_path: &SafePath,
    instances: &[SyncInstanceRef],
    report: &mut SyncReport,
) {
    let central = safe_path.to_path(synced_dir);

    // Migrate legacy links
    for inst in instances {
        if inst.disable_file_syncing || inst.is_running {
            continue;
        }
        let target = safe_path.to_path(&inst.dot_minecraft);
        if let Err(err) = migrate_link_to_real_file(
            &target,
            &central,
            synced_dir,
            &inst.name,
            file_target,
        ) {
            log::error!("Sync migration error for '{}' / {}: {}", inst.name, file_target, err);
            report
                .errors
                .push(format!("{} / '{}': {}", inst.name, file_target, err).into());
        }
    }

    // Adopt newest valid non-empty file if central doesn't exist or is newer on an instance
    let mut best_source: Option<(PathBuf, u64, Vec<u8>)> = None;
    let central_mtime = file_mtime_millis(&central);

    if is_non_empty_file(&central) {
        if let Ok(bytes) = std::fs::read(&central) {
            if validate_file_for_sync(file_target, &bytes).is_ok() {
                best_source = Some((central.clone(), central_mtime, bytes));
            } else {
                log::warn!("Central '{}' failed validation; skipping overwrite", file_target);
            }
        }
    }

    for inst in instances {
        if inst.disable_file_syncing || inst.is_running {
            continue;
        }
        let target = safe_path.to_path(&inst.dot_minecraft);
        if !is_non_empty_file(&target) {
            continue;
        }
        let mtime = file_mtime_millis(&target);
        let should_consider = best_source
            .as_ref()
            .is_none_or(|(_, prev_t, _)| mtime > *prev_t);
        if should_consider {
            if let Ok(bytes) = std::fs::read(&target) {
                match validate_file_for_sync(file_target, &bytes) {
                    Ok(()) => best_source = Some((target, mtime, bytes)),
                    Err(reason) => {
                        let msg = format!("{} / '{}': {} (skipped)", inst.name, file_target, reason);
                        log::warn!("Sync validation error: {}", msg);
                        report.errors.push(msg.into());
                    }
                }
            }
        }
    }

    let Some((source_path, _, source_bytes)) = best_source else {
        return;
    };

    if source_path != central {
        match backup_and_write_atomic(&central, &source_bytes) {
            Ok(Some(b)) => {
                report.backed_up_files.push(
                    format!(
                        "central / '{}' -> {}",
                        file_target,
                        b.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                );
            }
            Ok(None) => {}
            Err(err) => {
                let msg = format_io_error("write central file", &central, &err);
                log::error!("Sync error: {}", msg);
                report.errors.push(msg.into());
                return;
            }
        }
    }

    for inst in instances {
        if inst.disable_file_syncing || inst.is_running {
            continue;
        }
        let target = safe_path.to_path(&inst.dot_minecraft);
        if target.is_dir() && !linking::is_file_symlink(&target) {
            report.skipped_conflicts.push(
                format!(
                    "{} / '{}': a folder exists where a file is expected",
                    inst.name, file_target
                )
                .into(),
            );
            continue;
        }
        if let Ok(meta) = target.symlink_metadata() {
            if meta.permissions().readonly() {
                report.errors.push(
                    format!(
                        "{} / '{}': file is read-only",
                        inst.name, file_target
                    )
                    .into(),
                );
                continue;
            }
        }
        match backup_and_write_atomic(&target, &source_bytes) {
            Ok(Some(b)) => {
                report.synced_files += 1;
                report.backed_up_files.push(
                    format!(
                        "{} / '{}' -> {}",
                        inst.name,
                        file_target,
                        b.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                );
            }
            Ok(None) => {}
            Err(err) => {
                let msg = format_io_error("write synced file", &target, &err);
                log::error!("Sync error for '{}': {}", inst.name, msg);
                report
                    .errors
                    .push(format!("{} / '{}': {}", inst.name, file_target, msg).into());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public Entry Points
// ---------------------------------------------------------------------------

pub fn apply_to_all_instances(
    sync_targets: &SyncTargets,
    directories: &LauncherDirectories,
    instances: &mut BackendStateInstances,
) -> SyncReport {
    let instance_refs = SyncInstanceRef::from_instances(instances);
    apply_to_all_instances_raw(sync_targets, &directories.synced_dir, &instance_refs)
}

pub fn apply_to_instance(
    sync_targets: &SyncTargets,
    directories: &LauncherDirectories,
    dot_minecraft: Arc<Path>,
    instances: &mut BackendStateInstances,
) -> SyncReport {
    let instance_refs = SyncInstanceRef::from_instances(instances);
    let _guard = SYNC_MUTEX.lock();
    let mut report = SyncReport::default();

    // Structured file targets always coordinate across eligible instances so
    // bi-directional changes stay consistent.
    if sync_targets.files.contains("options.txt") {
        sync_options_across_instances(&directories.synced_dir, &instance_refs, &sync_targets.options_sync, &mut report);
    }
    if sync_targets.files.contains("servers.dat") {
        sync_servers_across_instances(&directories.synced_dir, &instance_refs, None, &mut report);
    }
    if sync_targets.files.contains("command_history.txt") {
        sync_command_history_across_instances(&directories.synced_dir, &instance_refs, &mut report);
    }
    for file_target in sync_targets.files.iter() {
        if is_merge_file(file_target) {
            continue;
        }
        if let Some(safe_path) = SafePath::new(file_target) {
            sync_copy_file_across_instances(&directories.synced_dir, file_target, &safe_path, &instance_refs, &mut report);
        }
    }

    if let Some(inst) = instance_refs.iter().find(|i| i.dot_minecraft == dot_minecraft) {
        let targets = if inst.disable_file_syncing {
            SyncTargets::default()
        } else {
            sync_targets.clone()
        };
        apply_folders_for_instance(&targets, &directories.synced_dir, inst, &mut report);
    }

    report
}

/// Immediately writes through a launcher UI edit of `servers.dat` from `source_dot_minecraft`
/// to the central shared store and propagates to all other stopped, non-overriding instances.
pub fn sync_servers_from_instance(
    sync_targets: &SyncTargets,
    directories: &LauncherDirectories,
    source_dot_minecraft: &Path,
    instances: &mut BackendStateInstances,
) -> SyncReport {
    let mut report = SyncReport::default();
    if !sync_targets.files.contains("servers.dat") {
        return report;
    }
    let instance_refs = SyncInstanceRef::from_instances(instances);
    let _guard = SYNC_MUTEX.lock();
    sync_servers_across_instances(
        &directories.synced_dir,
        &instance_refs,
        Some(source_dot_minecraft),
        &mut report,
    );
    report
}

pub fn apply_to_all_instances_raw(
    sync_targets: &SyncTargets,
    synced_dir: &Path,
    instances: &[SyncInstanceRef],
) -> SyncReport {
    let _guard = SYNC_MUTEX.lock();
    let mut report = SyncReport::default();

    if let Err(err) = std::fs::create_dir_all(synced_dir) {
        let msg = format_io_error("create synced directory", synced_dir, &err);
        log::error!("Sync error: {}", msg);
        report.errors.push(msg.into());
        return report;
    }

    log::info!(
        "Starting sync pass across {} instance(s) ({} file target(s), {} folder target(s))",
        instances.len(),
        sync_targets.files.len(),
        sync_targets.folders.len()
    );

    // 1. Structured bi-directional merges for options.txt, servers.dat, command_history.txt
    if sync_targets.files.contains("options.txt") {
        sync_options_across_instances(synced_dir, instances, &sync_targets.options_sync, &mut report);
    }
    if sync_targets.files.contains("servers.dat") {
        sync_servers_across_instances(synced_dir, instances, None, &mut report);
    }
    if sync_targets.files.contains("command_history.txt") {
        sync_command_history_across_instances(synced_dir, instances, &mut report);
    }

    // 2. Copy-based sync (with validation + backup) for hotbar.nbt and custom files
    for file_target in sync_targets.files.iter() {
        if is_merge_file(file_target) {
            continue;
        }
        let Some(safe_path) = SafePath::new(file_target) else {
            let msg = format!("Skipping unsafe file sync target '{}'", file_target);
            log::warn!("{}", msg);
            report.errors.push(msg.into());
            continue;
        };
        sync_copy_file_across_instances(synced_dir, file_target, &safe_path, instances, &mut report);
    }

    // 3. Folder links (NTFS junctions on Windows / symlinks on Unix) + stale link cleanup
    let empty_targets = SyncTargets::default();
    for instance in instances {
        let effective = if instance.disable_file_syncing {
            &empty_targets
        } else {
            sync_targets
        };
        apply_folders_for_instance(effective, synced_dir, instance, &mut report);
    }

    log::info!(
        "Sync pass complete: {} options merged, {} servers merged, {} files synced, {} folders linked, {} error(s), {} conflict(s), {} running skipped",
        report.merged_options,
        report.merged_servers,
        report.synced_files,
        report.linked_folders,
        report.errors.len(),
        report.skipped_conflicts.len(),
        report.skipped_running.len()
    );

    report
}

fn apply_folders_for_instance(
    sync_targets: &SyncTargets,
    synced_dir: &Path,
    instance: &SyncInstanceRef,
    report: &mut SyncReport,
) {
    if instance.is_running {
        if !report.skipped_running.contains(&instance.name) {
            report.skipped_running.push(instance.name.clone());
        }
        return;
    }

    let dot_minecraft = &instance.dot_minecraft;
    if let Err(err) = std::fs::create_dir_all(dot_minecraft) {
        let msg = format_io_error("create .minecraft directory", dot_minecraft, &err);
        log::error!("Sync error for '{}': {}", instance.name, msg);
        report.errors.push(format!("{}: {}", instance.name, msg).into());
        return;
    }

    // Remove stale links inside .minecraft pointing into synced_dir that are no longer enabled
    let mut dir_iterator = walkdir::WalkDir::new(dot_minecraft).into_iter();
    while let Some(Ok(entry)) = dir_iterator.next() {
        let entry_path = entry.path();
        if entry_path == dot_minecraft.as_ref() {
            continue;
        }
        if linking::is_link(entry_path) {
            let Ok(relative) = entry_path.relative_to(dot_minecraft.as_ref()) else {
                dir_iterator.skip_current_dir();
                continue;
            };
            let rel_str = relative.as_str();
            let is_dir_link = linking::is_dir_link(entry_path);

            if is_dir_link && sync_targets.folders.contains(rel_str) {
                dir_iterator.skip_current_dir();
                continue;
            }
            if !is_dir_link && sync_targets.files.contains(rel_str) && !is_merge_file(rel_str) {
                continue;
            }
            if let Some(target) = linking::read_target(entry_path) {
                if linking::path_is_under(&target, synced_dir) {
                    if is_dir_link {
                        dir_iterator.skip_current_dir();
                        match linking::unlink_dir(entry_path) {
                            Ok(()) => report.unlinked_folders += 1,
                            Err(err) => {
                                let msg = format_io_error("unlink stale folder link", entry_path, &err);
                                log::warn!("Sync error for '{}': {}", instance.name, msg);
                                report.errors.push(format!("{}: {}", instance.name, msg).into());
                            }
                        }
                    } else if let Err(err) = migrate_link_to_real_file(
                        entry_path,
                        &target,
                        synced_dir,
                        &instance.name,
                        rel_str,
                    ) {
                        log::warn!("Sync error for '{}': {}", instance.name, err);
                        report.errors.push(format!("{}: {}", instance.name, err).into());
                    } else {
                        report.unlinked_files += 1;
                    }
                    continue;
                }
            }
            if is_dir_link {
                dir_iterator.skip_current_dir();
            }
        }
    }

    for folder_target in sync_targets.folders.iter() {
        let Some(safe_path) = SafePath::new(folder_target) else {
            log::warn!("Skipping unsafe folder sync target: {}", folder_target);
            report.errors.push(
                format!(
                    "Skipping unsafe folder sync target '{}' for '{}'",
                    folder_target, instance.name
                )
                .into(),
            );
            continue;
        };
        let target_dir = safe_path.to_path(synced_dir);
        let link_path = safe_path.to_path(dot_minecraft);
        sync_folder_for_instance(
            folder_target,
            &instance.name,
            synced_dir,
            &target_dir,
            &link_path,
            report,
        );
    }
}

fn sync_folder_for_instance(
    folder_target: &str,
    instance_name: &str,
    synced_dir: &Path,
    target_dir: &Path,
    link_path: &Path,
    report: &mut SyncReport,
) {
    if linking::is_targeting(target_dir, link_path) {
        if !target_dir.is_dir() {
            if let Err(err) = std::fs::create_dir_all(target_dir) {
                report.errors.push(
                    format!(
                        "Failed to recreate missing synced folder '{}' for '{}': {}",
                        folder_target, instance_name, err
                    )
                    .into(),
                );
            }
        }
        return;
    }

    if linking::is_link(link_path) {
        let existing_target = linking::read_target(link_path);
        let is_broken = existing_target.as_ref().is_none_or(|t| !t.exists());
        let points_into_synced = existing_target
            .as_ref()
            .is_some_and(|t| linking::path_is_under(t, synced_dir));

        if !is_broken && !points_into_synced {
            report.skipped_conflicts.push(
                format!(
                    "{}: '{}' is already linked to a custom location, skipped",
                    instance_name, folder_target
                )
                .into(),
            );
            return;
        }

        if let Err(err) = std::fs::create_dir_all(target_dir) {
            report.errors.push(
                format!(
                    "Failed to create synced folder '{}' for '{}': {}",
                    folder_target, instance_name, err
                )
                .into(),
            );
            return;
        }
        if let Err(err) = linking::unlink_dir(link_path) {
            report.errors.push(
                format!(
                    "Failed to repair broken/outdated link '{}' in '{}': {}",
                    folder_target, instance_name, err
                )
                .into(),
            );
            return;
        }
        match linking::link_dir(target_dir, link_path) {
            Ok(()) => report.linked_folders += 1,
            Err(err) => report.errors.push(
                format_link_error(folder_target, instance_name, target_dir, &err).into(),
            ),
        }
        return;
    }

    if link_path.symlink_metadata().is_ok() {
        if is_empty_dir(link_path) {
            if let Err(err) = std::fs::create_dir_all(target_dir) {
                report.errors.push(
                    format!(
                        "Failed to create synced folder '{}' for '{}': {}",
                        folder_target, instance_name, err
                    )
                    .into(),
                );
                return;
            }
            if let Err(err) = std::fs::remove_dir(link_path) {
                report.errors.push(
                    format!(
                        "Failed to replace empty '{}' folder in '{}': {}",
                        folder_target, instance_name, err
                    )
                    .into(),
                );
                return;
            }
            match linking::link_dir(target_dir, link_path) {
                Ok(()) => report.linked_folders += 1,
                Err(err) => {
                    _ = std::fs::create_dir(link_path);
                    report.errors.push(
                        format_link_error(folder_target, instance_name, target_dir, &err).into(),
                    );
                }
            }
        } else {
            report.skipped_conflicts.push(
                format!(
                    "{}: '{}' already contains files, skipped to preserve data",
                    instance_name, folder_target
                )
                .into(),
            );
        }
        return;
    }

    if let Err(err) = std::fs::create_dir_all(target_dir) {
        report.errors.push(
            format!(
                "Failed to create synced folder '{}' for '{}': {}",
                folder_target, instance_name, err
            )
            .into(),
        );
        return;
    }
    if let Some(parent) = link_path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            report.errors.push(
                format!(
                    "Failed to create parent directory for '{}' in '{}': {}",
                    folder_target, instance_name, err
                )
                .into(),
            );
            return;
        }
    }
    match linking::link_dir(target_dir, link_path) {
        Ok(()) => report.linked_folders += 1,
        Err(err) => {
            report
                .errors
                .push(format_link_error(folder_target, instance_name, target_dir, &err).into());
        }
    }
}

fn format_link_error(
    folder_target: &str,
    instance_name: &str,
    target_dir: &Path,
    err: &std::io::Error,
) -> String {
    #[cfg(windows)]
    {
        format!(
            "Failed to create junction for '{}' in '{}' pointing to '{}': {}. Make sure both drives support NTFS junctions and you have write permissions.",
            folder_target,
            instance_name,
            target_dir.display(),
            err
        )
    }
    #[cfg(not(windows))]
    {
        format!(
            "Failed to create symlink for '{}' in '{}' pointing to '{}': {}",
            folder_target,
            instance_name,
            target_dir.display(),
            err
        )
    }
}

/// Safely removes all junctions/symlinks inside `dot_minecraft` that target
/// anywhere under `synced_dir`, without ever touching the shared synced data.
pub fn unlink_all_synced_dirs(dot_minecraft: &Path, synced_dir: &Path) -> std::io::Result<usize> {
    if !dot_minecraft.exists() {
        return Ok(0);
    }
    let mut unlinked = 0;
    let mut dir_iterator = walkdir::WalkDir::new(dot_minecraft).into_iter();
    while let Some(Ok(entry)) = dir_iterator.next() {
        let entry_path = entry.path();
        if entry_path == dot_minecraft {
            continue;
        }
        if linking::is_link(entry_path) {
            if let Some(target) = linking::read_target(entry_path) {
                if linking::path_is_under(&target, synced_dir) {
                    if linking::is_dir_link(entry_path) {
                        dir_iterator.skip_current_dir();
                        linking::unlink_dir(entry_path)?;
                    } else {
                        linking::unlink_file_link(entry_path)?;
                    }
                    unlinked += 1;
                    continue;
                }
            }
            if linking::is_dir_link(entry_path) {
                dir_iterator.skip_current_dir();
            }
        }
    }
    Ok(unlinked)
}

// ---------------------------------------------------------------------------
// Honest On-Disk Sync State Computation
// ---------------------------------------------------------------------------

pub fn get_sync_state(
    sync_targets: &SyncTargets,
    instances: &mut BackendStateInstances,
    directories: &LauncherDirectories,
) -> std::io::Result<SyncState> {
    let instance_refs = SyncInstanceRef::from_instances(instances);
    Ok(get_sync_state_raw(
        sync_targets,
        &instance_refs,
        &directories.synced_dir,
    ))
}

pub fn get_sync_state_raw(
    sync_targets: &SyncTargets,
    instances: &[SyncInstanceRef],
    synced_dir: &Path,
) -> SyncState {
    let syncable: Vec<&SyncInstanceRef> = instances
        .iter()
        .filter(|i| !i.disable_file_syncing)
        .collect();
    let total = syncable.len();
    let mut entries = BTreeMap::default();

    // Collect all discovered options.txt keys for the per-setting UI
    let mut all_option_keys: BTreeSet<String> = DEFAULT_EXCLUDED_OPTION_KEYS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let central_options = read_options_file(&synced_dir.join("options.txt")).ok().flatten();
    if let Some(ref co) = central_options {
        for k in co.values.keys() {
            all_option_keys.insert(k.clone());
        }
    }
    for inst in &syncable {
        if let Ok(Some(io)) = read_options_file(&inst.dot_minecraft.join("options.txt")) {
            for k in io.values.keys() {
                all_option_keys.insert(k.clone());
            }
        }
    }
    let options_keys: Vec<(Arc<str>, bool, bool)> = all_option_keys
        .into_iter()
        .map(|k| {
            let is_default_excluded = DEFAULT_EXCLUDED_OPTION_KEYS.contains(&k.as_str());
            let is_synced = should_sync_option_key(&k, &sync_targets.options_sync);
            (Arc::from(k), is_synced, is_default_excluded)
        })
        .collect();

    let central_servers = crate::servers::read_servers_nbt(&synced_dir.join("servers.dat"))
        .ok()
        .flatten()
        .map(|n| extract_server_map(&n));

    for file_target in sync_targets.files.iter() {
        let mechanism: Arc<str> = if is_merge_file(file_target) {
            "merge".into()
        } else {
            "copy".into()
        };

        let Some(safe_file) = SafePath::new(file_target) else {
            let all_names: Vec<Arc<str>> = syncable.iter().map(|i| i.name.clone()).collect();
            let reasons = all_names
                .iter()
                .map(|n| (n.clone(), Arc::from("Invalid or unsafe file path")))
                .collect();
            let statuses = all_names
                .iter()
                .map(|n| SyncInstanceStatus {
                    name: n.clone(),
                    status: "Error".into(),
                    reason: Some("Invalid or unsafe file path".into()),
                })
                .collect();
            entries.insert(
                file_target.clone(),
                SyncTargetState {
                    enabled: true,
                    is_file: true,
                    sync_count: 0,
                    cannot_sync_count: total,
                    cannot_sync_instances: all_names,
                    cannot_sync_reasons: reasons,
                    not_synced_instances: Vec::new(),
                    mechanism,
                    instance_statuses: statuses,
                },
            );
            continue;
        };

        let mut sync_count = 0;
        let mut cannot_sync_instances = Vec::new();
        let mut cannot_sync_reasons = Vec::new();
        let mut not_synced_instances = Vec::new();
        let mut instance_statuses = Vec::new();

        for inst in &syncable {
            if file_target.as_ref() == "options.txt" && inst.override_options {
                instance_statuses.push(SyncInstanceStatus {
                    name: inst.name.clone(),
                    status: "Override".into(),
                    reason: Some("Keeping this instance's own options.txt".into()),
                });
                continue;
            }
            if file_target.as_ref() == "servers.dat" && inst.override_servers {
                instance_statuses.push(SyncInstanceStatus {
                    name: inst.name.clone(),
                    status: "Override".into(),
                    reason: Some("Keeping this instance's own servers.dat".into()),
                });
                continue;
            }
            if inst.is_running {
                not_synced_instances.push(inst.name.clone());
                instance_statuses.push(SyncInstanceStatus {
                    name: inst.name.clone(),
                    status: "Running".into(),
                    reason: Some("Instance is running; will sync when it closes".into()),
                });
                continue;
            }

            let target = safe_file.to_path(&inst.dot_minecraft);
            if target.is_dir() && !linking::is_file_symlink(&target) {
                cannot_sync_instances.push(inst.name.clone());
                cannot_sync_reasons.push((inst.name.clone(), Arc::from("A folder exists where a file is expected")));
                instance_statuses.push(SyncInstanceStatus {
                    name: inst.name.clone(),
                    status: "Conflict".into(),
                    reason: Some("A folder exists where a file is expected".into()),
                });
                continue;
            }

            match file_target.as_ref() {
                "options.txt" => match read_options_file(&target) {
                    Err(e) => {
                        cannot_sync_instances.push(inst.name.clone());
                        cannot_sync_reasons.push((inst.name.clone(), Arc::from(e.as_str())));
                        instance_statuses.push(SyncInstanceStatus {
                            name: inst.name.clone(),
                            status: "Error".into(),
                            reason: Some(Arc::from(e)),
                        });
                    }
                    Ok(inst_opts) => {
                        if let Some(ref co) = central_options {
                            let c_sub = co.synced_subset(&sync_targets.options_sync);
                            let i_sub = inst_opts
                                .as_ref()
                                .map(|o| o.synced_subset(&sync_targets.options_sync))
                                .unwrap_or_default();
                            if c_sub == i_sub {
                                sync_count += 1;
                                instance_statuses.push(SyncInstanceStatus {
                                    name: inst.name.clone(),
                                    status: "Synced".into(),
                                    reason: None,
                                });
                            } else {
                                not_synced_instances.push(inst.name.clone());
                                instance_statuses.push(SyncInstanceStatus {
                                    name: inst.name.clone(),
                                    status: "Out of sync".into(),
                                    reason: Some("Some synced options differ from shared store".into()),
                                });
                            }
                        } else {
                            sync_count += 1;
                            instance_statuses.push(SyncInstanceStatus {
                                name: inst.name.clone(),
                                status: "Synced".into(),
                                reason: Some("Waiting for first options.txt".into()),
                            });
                        }
                    }
                },
                "servers.dat" => match crate::servers::read_servers_nbt(&target) {
                    Err(e) => {
                        let reason = format!("Corrupted servers.dat: {}", e);
                        cannot_sync_instances.push(inst.name.clone());
                        cannot_sync_reasons.push((inst.name.clone(), Arc::from(reason.as_str())));
                        instance_statuses.push(SyncInstanceStatus {
                            name: inst.name.clone(),
                            status: "Error".into(),
                            reason: Some(Arc::from(reason)),
                        });
                    }
                    Ok(inst_nbt) => {
                        if let Some(ref cs) = central_servers {
                            let is_map = inst_nbt
                                .as_ref()
                                .map(extract_server_map)
                                .unwrap_or_default();
                            if servers_maps_equal(cs, &is_map) {
                                sync_count += 1;
                                instance_statuses.push(SyncInstanceStatus {
                                    name: inst.name.clone(),
                                    status: "Synced".into(),
                                    reason: None,
                                });
                            } else {
                                not_synced_instances.push(inst.name.clone());
                                instance_statuses.push(SyncInstanceStatus {
                                    name: inst.name.clone(),
                                    status: "Out of sync".into(),
                                    reason: Some("Server list differs from shared store".into()),
                                });
                            }
                        } else {
                            sync_count += 1;
                            instance_statuses.push(SyncInstanceStatus {
                                name: inst.name.clone(),
                                status: "Synced".into(),
                                reason: Some("Waiting for first servers.dat".into()),
                            });
                        }
                    }
                },
                _ => {
                    let central = safe_file.to_path(synced_dir);
                    if let Ok(meta) = target.symlink_metadata() {
                        if meta.permissions().readonly() && !files_have_same_bytes(&central, &target) {
                            cannot_sync_instances.push(inst.name.clone());
                            cannot_sync_reasons.push((inst.name.clone(), Arc::from("File is read-only")));
                            instance_statuses.push(SyncInstanceStatus {
                                name: inst.name.clone(),
                                status: "Error".into(),
                                reason: Some("File is read-only".into()),
                            });
                            continue;
                        }
                    }
                    if !is_non_empty_file(&central) || files_have_same_bytes(&central, &target) {
                        sync_count += 1;
                        instance_statuses.push(SyncInstanceStatus {
                            name: inst.name.clone(),
                            status: "Synced".into(),
                            reason: None,
                        });
                    } else {
                        not_synced_instances.push(inst.name.clone());
                        instance_statuses.push(SyncInstanceStatus {
                            name: inst.name.clone(),
                            status: "Out of sync".into(),
                            reason: Some("File differs from shared store".into()),
                        });
                    }
                }
            }
        }

        cannot_sync_instances.sort_by_key(|name| name.to_ascii_lowercase());
        cannot_sync_reasons.sort_by_key(|(name, _)| name.to_ascii_lowercase());
        not_synced_instances.sort_by_key(|name| name.to_ascii_lowercase());
        instance_statuses.sort_by_key(|s| s.name.to_ascii_lowercase());

        entries.insert(
            file_target.clone(),
            SyncTargetState {
                enabled: true,
                is_file: true,
                sync_count,
                cannot_sync_count: cannot_sync_instances.len(),
                cannot_sync_instances,
                cannot_sync_reasons,
                not_synced_instances,
                mechanism,
                instance_statuses,
            },
        );
    }

    let mut disabled = Vec::new();
    for default_folder in DEFAULT_FOLDERS.iter() {
        if !sync_targets.folders.contains(default_folder) {
            disabled.push(default_folder.clone());
        }
    }

    for (folder_target, enabled) in sync_targets
        .folders
        .iter()
        .map(|f| (f, true))
        .chain(disabled.iter().map(|f| (f, false)))
    {
        let Some(safe_path) = SafePath::new(folder_target) else {
            entries.insert(
                folder_target.clone(),
                SyncTargetState {
                    enabled,
                    is_file: false,
                    sync_count: 0,
                    cannot_sync_count: total,
                    cannot_sync_instances: syncable.iter().map(|i| i.name.clone()).collect(),
                    cannot_sync_reasons: syncable
                        .iter()
                        .map(|i| (i.name.clone(), Arc::from("Invalid or unsafe folder path")))
                        .collect(),
                    not_synced_instances: Vec::new(),
                    mechanism: "link".into(),
                    instance_statuses: Vec::new(),
                },
            );
            continue;
        };

        let target_dir = safe_path.to_path(synced_dir);
        let mut sync_count = 0;
        let mut cannot_sync_instances = Vec::new();
        let mut cannot_sync_reasons = Vec::new();
        let mut not_synced_instances = Vec::new();
        let mut instance_statuses = Vec::new();

        for inst in &syncable {
            let path = safe_path.to_path(&inst.dot_minecraft);
            if linking::is_targeting(&target_dir, &path) && target_dir.is_dir() {
                sync_count += 1;
                instance_statuses.push(SyncInstanceStatus {
                    name: inst.name.clone(),
                    status: "Synced".into(),
                    reason: None,
                });
            } else if linking::is_link(&path) {
                let existing_target = linking::read_target(&path);
                let is_broken = existing_target.as_ref().is_none_or(|t| !t.exists());
                let points_into_synced = existing_target
                    .as_ref()
                    .is_some_and(|t| linking::path_is_under(t, synced_dir));
                if !is_broken && !points_into_synced {
                    cannot_sync_instances.push(inst.name.clone());
                    cannot_sync_reasons.push((inst.name.clone(), Arc::from("Linked to a custom location outside synced folder")));
                    instance_statuses.push(SyncInstanceStatus {
                        name: inst.name.clone(),
                        status: "Conflict".into(),
                        reason: Some("Linked to a custom location outside synced folder".into()),
                    });
                } else {
                    not_synced_instances.push(inst.name.clone());
                    instance_statuses.push(SyncInstanceStatus {
                        name: inst.name.clone(),
                        status: "Out of sync".into(),
                        reason: Some("Link is broken or outdated (click Repair)".into()),
                    });
                }
            } else if path.symlink_metadata().is_ok() && !is_empty_dir(&path) {
                cannot_sync_instances.push(inst.name.clone());
                cannot_sync_reasons.push((inst.name.clone(), Arc::from("Folder already exists and is not empty")));
                instance_statuses.push(SyncInstanceStatus {
                    name: inst.name.clone(),
                    status: "Conflict".into(),
                    reason: Some("Folder already exists and is not empty".into()),
                });
            } else {
                not_synced_instances.push(inst.name.clone());
                instance_statuses.push(SyncInstanceStatus {
                    name: inst.name.clone(),
                    status: "Out of sync".into(),
                    reason: Some("Folder is not linked yet".into()),
                });
            }
        }

        cannot_sync_instances.sort_by_key(|name| name.to_ascii_lowercase());
        cannot_sync_reasons.sort_by_key(|(name, _)| name.to_ascii_lowercase());
        not_synced_instances.sort_by_key(|name| name.to_ascii_lowercase());
        instance_statuses.sort_by_key(|s| s.name.to_ascii_lowercase());

        entries.insert(
            folder_target.clone(),
            SyncTargetState {
                enabled,
                is_file: false,
                sync_count,
                cannot_sync_count: cannot_sync_instances.len(),
                cannot_sync_instances,
                cannot_sync_reasons,
                not_synced_instances,
                mechanism: "link".into(),
                instance_statuses,
            },
        );
    }

    SyncState {
        sync_folder: synced_dir.into(),
        targets: entries,
        total_count: total,
        options_keys,
    }
}

fn is_empty_dir(path: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    if !meta.is_dir() || meta.file_type().is_symlink() || linking::is_link(path) {
        return false;
    }
    let Ok(mut read_dir) = path.read_dir() else {
        return false;
    };
    read_dir.next().is_none()
}

static DEFAULT_FOLDERS: Lazy<Vec<Arc<str>>> = Lazy::new(|| {
    [
        "saves",
        "config",
        "screenshots",
        "resourcepacks",
        "downloads",
        "shaderpacks",
        "flashback",
        "Distant_Horizons_server_data",
        ".voxy",
        "xaero",
        "journeymap",
        ".bobby",
        "schematics",
    ]
    .into_iter()
    .map(Arc::from)
    .collect()
});

pub fn enable_all(
    name: &str,
    is_file: bool,
    instances: &mut BackendStateInstances,
    directories: &LauncherDirectories,
    options_sync: &OptionsSyncConfig,
) -> std::io::Result<SyncReport> {
    if is_file {
        let instance_refs = SyncInstanceRef::from_instances(instances);
        let _guard = SYNC_MUTEX.lock();
        let mut report = SyncReport::default();
        match name {
            "options.txt" => {
                sync_options_across_instances(&directories.synced_dir, &instance_refs, options_sync, &mut report);
            }
            "servers.dat" => {
                sync_servers_across_instances(&directories.synced_dir, &instance_refs, None, &mut report);
            }
            "command_history.txt" => {
                sync_command_history_across_instances(&directories.synced_dir, &instance_refs, &mut report);
            }
            _ => {
                let Some(safe_path) = SafePath::new(name) else {
                    report.errors.push(format!("Unsafe file sync target: {}", name).into());
                    return Ok(report);
                };
                sync_copy_file_across_instances(&directories.synced_dir, name, &safe_path, &instance_refs, &mut report);
            }
        }
        return Ok(report);
    }

    let Some(safe_path) = SafePath::new(name) else {
        let mut r = SyncReport::default();
        r.errors.push(format!("Unsafe folder sync target: {}", name).into());
        return Ok(r);
    };

    let instance_refs = SyncInstanceRef::from_instances(instances);
    let target_dir = safe_path.to_path(&directories.synced_dir);
    let mut report = SyncReport::default();

    let mut pending_paths = Vec::new();
    for instance in &instance_refs {
        if instance.disable_file_syncing || instance.is_running {
            continue;
        }
        let path = safe_path.to_path(&instance.dot_minecraft);
        if linking::is_targeting(&target_dir, &path) {
            continue;
        }
        if linking::is_link(&path) {
            let existing_target = linking::read_target(&path);
            let is_broken = existing_target.as_ref().is_none_or(|t| !t.exists());
            let points_into_synced = existing_target
                .as_ref()
                .is_some_and(|t| linking::path_is_under(t, &directories.synced_dir));
            if !is_broken && !points_into_synced {
                report.skipped_conflicts.push(
                    format!("{}: '{}' is already linked to a custom location", instance.name, name).into(),
                );
                return Ok(report);
            }
            pending_paths.push(path);
        } else if path.symlink_metadata().is_ok() && !is_empty_dir(&path) {
            report.skipped_conflicts.push(
                format!("{}: '{}' already exists and is not empty", instance.name, name).into(),
            );
            return Ok(report);
        } else {
            pending_paths.push(path);
        }
    }

    std::fs::create_dir_all(&target_dir)?;

    for path in &pending_paths {
        if linking::is_link(path) {
            linking::unlink_dir(path)?;
        } else if is_empty_dir(path) {
            std::fs::remove_dir(path)?;
        }
        if let Some(parent) = path.parent() {
            _ = std::fs::create_dir_all(parent);
        }
        linking::link_dir(&target_dir, path)?;
        report.linked_folders += 1;
    }

    Ok(report)
}

pub fn disable_all(
    name: &str,
    is_file: bool,
    directories: &LauncherDirectories,
) -> std::io::Result<()> {
    let Some(safe_path) = SafePath::new(name) else {
        log::warn!("Skipping sync disable because it is not a safe path: {}", name);
        return Ok(());
    };

    let mut paths = Vec::new();
    let read_dir = std::fs::read_dir(&directories.instances_dir)?;
    for entry in read_dir {
        paths.push(safe_path.to_path(&entry?.path().join(".minecraft")));
    }

    if is_file {
        let central = safe_path.to_path(&directories.synced_dir);
        for path in &paths {
            let _ = migrate_link_to_real_file(path, &central, &directories.synced_dir, "instance", name);
        }
        return Ok(());
    }

    let target_dir = safe_path.to_path(&directories.synced_dir);
    for path in &paths {
        linking::unlink_dir_if_targeting(&target_dir, path)?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Platform Linking Helpers (for Folders & Legacy Link Migration)
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod linking {
    use std::path::{Path, PathBuf};

    pub fn link_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(original, link)
    }

    pub fn read_target(link: &Path) -> Option<PathBuf> {
        std::fs::read_link(link).ok()
    }

    pub fn is_link(path: &Path) -> bool {
        path.symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }

    pub fn is_file_symlink(path: &Path) -> bool {
        is_link(path) && !path.is_dir()
    }

    pub fn is_dir_link(path: &Path) -> bool {
        is_link(path) && path.is_dir()
    }

    pub fn paths_match(a: &Path, b: &Path) -> bool {
        if a == b {
            return true;
        }
        match (a.canonicalize(), b.canonicalize()) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }

    pub fn path_is_under(path: &Path, base: &Path) -> bool {
        if path.starts_with(base) {
            return true;
        }
        match (path.canonicalize(), base.canonicalize()) {
            (Ok(cp), Ok(cb)) => cp.starts_with(&cb),
            _ => false,
        }
    }

    pub fn is_targeting(original: &Path, link: &Path) -> bool {
        let Some(target) = read_target(link) else {
            return false;
        };
        paths_match(&target, original)
    }

    pub fn unlink_dir(link: &Path) -> std::io::Result<()> {
        std::fs::remove_file(link)
    }

    pub fn unlink_file_link(link: &Path) -> std::io::Result<()> {
        std::fs::remove_file(link)
    }

    pub fn unlink_dir_if_targeting(original: &Path, link: &Path) -> std::io::Result<()> {
        if is_targeting(original, link) {
            unlink_dir(link)?;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod linking {
    use std::path::{Path, PathBuf};

    fn normalize_windows_path(path: &Path) -> String {
        let s = path.to_string_lossy();
        let stripped = s
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{}", rest))
            .or_else(|| s.strip_prefix(r"\\?\").map(|rest| rest.to_string()))
            .unwrap_or_else(|| s.to_string());
        stripped
            .replace('/', r"\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }

    pub fn link_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        junction::create(original, link)
    }

    pub fn read_target(link: &Path) -> Option<PathBuf> {
        junction::get_target(link)
            .ok()
            .or_else(|| std::fs::read_link(link).ok())
    }

    pub fn is_link(path: &Path) -> bool {
        if junction::exists(path).unwrap_or(false) {
            return true;
        }
        path.symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }

    pub fn is_file_symlink(path: &Path) -> bool {
        if junction::exists(path).unwrap_or(false) {
            return false;
        }
        path.symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }

    pub fn is_dir_link(path: &Path) -> bool {
        junction::exists(path).unwrap_or(false)
    }

    pub fn paths_match(a: &Path, b: &Path) -> bool {
        normalize_windows_path(a) == normalize_windows_path(b)
    }

    pub fn path_is_under(path: &Path, base: &Path) -> bool {
        let p = normalize_windows_path(path);
        let b = normalize_windows_path(base);
        if p == b {
            return true;
        }
        if let Some(rest) = p.strip_prefix(&b) {
            return rest.starts_with('\\');
        }
        false
    }

    pub fn is_targeting(original: &Path, link: &Path) -> bool {
        let Some(target) = read_target(link) else {
            return false;
        };
        paths_match(&target, original)
    }

    pub fn unlink_dir(link: &Path) -> std::io::Result<()> {
        if junction::exists(link).unwrap_or(false) {
            junction::delete(link)
        } else {
            std::fs::remove_dir(link).or_else(|_| std::fs::remove_file(link))
        }
    }

    pub fn unlink_file_link(link: &Path) -> std::io::Result<()> {
        std::fs::remove_file(link)
    }

    pub fn unlink_dir_if_targeting(original: &Path, link: &Path) -> std::io::Result<()> {
        if is_targeting(original, link) {
            unlink_dir(link)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Comprehensive Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "pandora_sync_v2_{}_{}_{}",
            prefix,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_targets(files: &[&str], folders: &[&str]) -> SyncTargets {
        let mut t = SyncTargets::default();
        for f in files {
            t.files.insert((*f).into());
        }
        for d in folders {
            t.folders.insert((*d).into());
        }
        t
    }

    fn make_inst(name: &str, dot_mc: &Path) -> SyncInstanceRef {
        SyncInstanceRef {
            name: name.into(),
            dot_minecraft: dot_mc.to_path_buf().into(),
            disable_file_syncing: false,
            override_options: false,
            override_servers: false,
            is_running: false,
        }
    }

    fn write_servers_file(path: &Path, servers: &[(&str, &str, Option<&str>, Option<(&str, i32)>)]) {
        let mut nbt = NBT::default();
        {
            let mut root = nbt.as_compound_mut().unwrap();
            let mut list = root.create_list("servers", TAG_COMPOUND_ID);
            for (name, ip, icon, custom) in servers {
                let mut e = list.create_compound();
                e.insert_string("name", (*name).to_string());
                e.insert_string("ip", (*ip).to_string());
                if let Some(ic) = icon {
                    e.insert_string("icon", (*ic).to_string());
                }
                if let Some((k, v)) = custom {
                    e.insert_int(*k, *v);
                }
            }
        }
        let bytes = nbt::encode::write_named(&nbt);
        std::fs::write(path, bytes).unwrap();
    }

    fn read_server_ips(path: &Path) -> Vec<String> {
        crate::servers::list_raw_servers(path)
            .unwrap()
            .into_iter()
            .map(|s| s.ip)
            .collect()
    }

    #[test]
    fn options_per_setting_merge_and_machine_specific_defaults() {
        let root = make_temp_dir("opts_merge");
        let synced_dir = root.join("synced");
        let a_mc = root.join("instances/A/.minecraft");
        let b_mc = root.join("instances/B/.minecraft");
        std::fs::create_dir_all(&a_mc).unwrap();
        std::fs::create_dir_all(&b_mc).unwrap();

        std::fs::write(
            a_mc.join("options.txt"),
            "fov:90\ngamma:0.8\nguiScale:2\nlang:en_us\nfullscreen:true\nmod_custom.toggle:true\n",
        )
        .unwrap();
        std::fs::write(
            b_mc.join("options.txt"),
            "fov:70\nguiScale:4\nlang:id_id\nfullscreen:false\n",
        )
        .unwrap();

        let targets = make_targets(&["options.txt"], &[]);
        let instances = vec![make_inst("A", &a_mc), make_inst("B", &b_mc)];

        // Initial sync establishes central + baselines
        let r1 = apply_to_all_instances_raw(&targets, &synced_dir, &instances);
        assert!(r1.errors.is_empty(), "errors: {:?}", r1.errors);

        let b_after = read_options_file(&b_mc.join("options.txt")).unwrap().unwrap();
        // Machine-specific values preserved locally on B!
        assert_eq!(b_after.values.get("guiScale").map(String::as_str), Some("4"));
        assert_eq!(b_after.values.get("lang").map(String::as_str), Some("id_id"));
        assert_eq!(b_after.values.get("fullscreen").map(String::as_str), Some("false"));
        // Mod-added unknown key synced automatically!
        assert_eq!(b_after.values.get("mod_custom.toggle").map(String::as_str), Some("true"));

        // Now edit fov on B -> must propagate to A on next sync!
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut b_edit = b_after;
        b_edit.set("fov".into(), "110".into());
        std::fs::write(b_mc.join("options.txt"), b_edit.serialize()).unwrap();

        let r2 = apply_to_all_instances_raw(&targets, &synced_dir, &instances);
        assert!(r2.errors.is_empty(), "errors: {:?}", r2.errors);

        let a_after = read_options_file(&a_mc.join("options.txt")).unwrap().unwrap();
        assert_eq!(a_after.values.get("fov").map(String::as_str), Some("110"));
        assert_eq!(a_after.values.get("guiScale").map(String::as_str), Some("2"));
        assert_eq!(a_after.values.get("lang").map(String::as_str), Some("en_us"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn options_reset_to_defaults_does_not_wipe_central() {
        let root = make_temp_dir("opts_reset");
        let synced_dir = root.join("synced");
        let a_mc = root.join("instances/A/.minecraft");
        std::fs::create_dir_all(&a_mc).unwrap();

        let full_opts = (0..15)
            .map(|i| format!("key_{}:val_{}", i, i))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(a_mc.join("options.txt"), &full_opts).unwrap();

        let targets = make_targets(&["options.txt"], &[]);
        let instances = vec![make_inst("A", &a_mc)];
        apply_to_all_instances_raw(&targets, &synced_dir, &instances);

        // Simulate Minecraft resetting options.txt to a tiny stub
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(a_mc.join("options.txt"), "key_0:default\n").unwrap();

        apply_to_all_instances_raw(&targets, &synced_dir, &instances);

        let restored = read_options_file(&a_mc.join("options.txt")).unwrap().unwrap();
        assert_eq!(restored.values.get("key_0").map(String::as_str), Some("val_0"));
        assert_eq!(restored.values.get("key_14").map(String::as_str), Some("val_14"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn servers_merge_adds_edits_deletes_and_preserves_unknown_nbt() {
        let root = make_temp_dir("servers_merge");
        let synced_dir = root.join("synced");
        let a_mc = root.join("instances/A/.minecraft");
        let b_mc = root.join("instances/B/.minecraft");
        std::fs::create_dir_all(&a_mc).unwrap();
        std::fs::create_dir_all(&b_mc).unwrap();

        write_servers_file(
            &a_mc.join("servers.dat"),
            &[("Alpha", "alpha.example.com", Some("ICON_A"), Some(("customTag", 77)))],
        );
        write_servers_file(
            &b_mc.join("servers.dat"),
            &[("Beta", "beta.example.com", None, None)],
        );

        let targets = make_targets(&["servers.dat"], &[]);
        let instances = vec![make_inst("A", &a_mc), make_inst("B", &b_mc)];

        let r1 = apply_to_all_instances_raw(&targets, &synced_dir, &instances);
        assert!(r1.errors.is_empty(), "errors: {:?}", r1.errors);
        assert_eq!(read_server_ips(&a_mc.join("servers.dat")).len(), 2);
        assert_eq!(read_server_ips(&b_mc.join("servers.dat")).len(), 2);

        // Verify unknown tag & icon survived merge into B
        let b_nbt = crate::servers::read_servers_nbt(&b_mc.join("servers.dat")).unwrap().unwrap();
        let b_map = extract_server_map(&b_nbt);
        let (_, alpha_comp_nbt) = b_map.get("alpha.example.com").unwrap();
        let alpha_comp = alpha_comp_nbt.as_compound().unwrap();
        assert_eq!(alpha_comp.find_string("icon").map(String::as_str), Some("ICON_A"));
        assert_eq!(alpha_comp.find_int("customTag"), Some(&77));

        // Edit Alpha name on B -> propagates to A
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_servers_file(
            &b_mc.join("servers.dat"),
            &[
                ("Alpha Renamed", "alpha.example.com", Some("ICON_A"), Some(("customTag", 77))),
                ("Beta", "beta.example.com", None, None),
            ],
        );
        apply_to_all_instances_raw(&targets, &synced_dir, &instances);
        let a_list = crate::servers::list_raw_servers(&a_mc.join("servers.dat")).unwrap();
        assert!(a_list.iter().any(|s| s.name == "Alpha Renamed"));

        // Delete Beta on A -> tombstone propagates deletion to B
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_servers_file(
            &a_mc.join("servers.dat"),
            &[("Alpha Renamed", "alpha.example.com", Some("ICON_A"), Some(("customTag", 77)))],
        );
        apply_to_all_instances_raw(&targets, &synced_dir, &instances);
        assert_eq!(read_server_ips(&b_mc.join("servers.dat")), vec!["alpha.example.com"]);

        // Corrupted file on B is never overwritten and reports an error
        let junk = b"\x09\xff\x01corrupted-nbt";
        std::fs::write(b_mc.join("servers.dat"), junk).unwrap();
        let r_bad = apply_to_all_instances_raw(&targets, &synced_dir, &instances);
        assert!(!r_bad.errors.is_empty());
        assert_eq!(std::fs::read(b_mc.join("servers.dat")).unwrap(), junk);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bidirectional_propagation_across_three_instances() {
        let root = make_temp_dir("three_instances");
        let synced_dir = root.join("synced");
        let a_mc = root.join("instances/A/.minecraft");
        let b_mc = root.join("instances/B/.minecraft");
        let c_mc = root.join("instances/C/.minecraft");
        std::fs::create_dir_all(&a_mc).unwrap();
        std::fs::create_dir_all(&b_mc).unwrap();
        std::fs::create_dir_all(&c_mc).unwrap();

        std::fs::write(a_mc.join("options.txt"), "fov:80\ngamma:0.5\n").unwrap();
        write_servers_file(&b_mc.join("servers.dat"), &[("Hub", "hub.example.com", None, None)]);

        let targets = make_targets(&["options.txt", "servers.dat"], &[]);
        let instances = vec![make_inst("A", &a_mc), make_inst("B", &b_mc), make_inst("C", &c_mc)];

        apply_to_all_instances_raw(&targets, &synced_dir, &instances);

        // C gets both A's options and B's servers!
        let c_opts = read_options_file(&c_mc.join("options.txt")).unwrap().unwrap();
        assert_eq!(c_opts.values.get("fov").map(String::as_str), Some("80"));
        assert_eq!(read_server_ips(&c_mc.join("servers.dat")), vec!["hub.example.com"]);

        // Now C modifies gamma -> propagates back to A and B
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut c_edit = c_opts;
        c_edit.set("gamma".into(), "1.0".into());
        std::fs::write(c_mc.join("options.txt"), c_edit.serialize()).unwrap();
        apply_to_all_instances_raw(&targets, &synced_dir, &instances);

        assert_eq!(
            read_options_file(&a_mc.join("options.txt")).unwrap().unwrap().values.get("gamma").map(String::as_str),
            Some("1.0")
        );
        assert_eq!(
            read_options_file(&b_mc.join("options.txt")).unwrap().unwrap().values.get("gamma").map(String::as_str),
            Some("1.0")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn per_instance_overrides_keep_own_options_and_servers() {
        let root = make_temp_dir("overrides");
        let synced_dir = root.join("synced");
        let a_mc = root.join("instances/A/.minecraft");
        let b_mc = root.join("instances/B/.minecraft");
        std::fs::create_dir_all(&a_mc).unwrap();
        std::fs::create_dir_all(&b_mc).unwrap();

        std::fs::write(a_mc.join("options.txt"), "fov:95\n").unwrap();
        std::fs::write(b_mc.join("options.txt"), "fov:60\n").unwrap();
        write_servers_file(&a_mc.join("servers.dat"), &[("Main", "main.example.com", None, None)]);
        write_servers_file(&b_mc.join("servers.dat"), &[("Private", "priv.example.com", None, None)]);

        let targets = make_targets(&["options.txt", "servers.dat"], &[]);
        let mut b = make_inst("B", &b_mc);
        b.override_options = true;
        b.override_servers = true;
        let instances = vec![make_inst("A", &a_mc), b];

        apply_to_all_instances_raw(&targets, &synced_dir, &instances);

        assert_eq!(
            read_options_file(&b_mc.join("options.txt")).unwrap().unwrap().values.get("fov").map(String::as_str),
            Some("60")
        );
        assert_eq!(read_server_ips(&b_mc.join("servers.dat")), vec!["priv.example.com"]);
        assert_eq!(read_server_ips(&a_mc.join("servers.dat")), vec!["main.example.com"]);

        let state = get_sync_state_raw(&targets, &instances, &synced_dir);
        let b_status = state
            .targets
            .get("options.txt")
            .unwrap()
            .instance_statuses
            .iter()
            .find(|s| s.name.as_ref() == "B")
            .unwrap();
        assert_eq!(b_status.status.as_ref(), "Override");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migration_from_legacy_fallback_and_hardlink() {
        let root = make_temp_dir("migration");
        let synced_dir = root.join("synced");
        let a_mc = root.join("instances/A/.minecraft");
        std::fs::create_dir_all(&synced_dir).unwrap();
        std::fs::create_dir_all(&a_mc).unwrap();

        let fallback = synced_dir.join("fallback_options.txt");
        std::fs::write(&fallback, "fov:105\ngamma:0.9\n").unwrap();
        // Simulate old hardlink setup
        std::fs::hard_link(&fallback, a_mc.join("options.txt")).unwrap();

        let targets = make_targets(&["options.txt"], &[]);
        let instances = vec![make_inst("A", &a_mc)];
        let report = apply_to_all_instances_raw(&targets, &synced_dir, &instances);
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

        let central = synced_dir.join("options.txt");
        assert!(central.is_file());
        assert_eq!(
            read_options_file(&central).unwrap().unwrap().values.get("fov").map(String::as_str),
            Some("105")
        );
        assert_eq!(
            read_options_file(&a_mc.join("options.txt")).unwrap().unwrap().values.get("fov").map(String::as_str),
            Some("105")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rolling_backups_keep_only_max_recent() {
        let root = make_temp_dir("backups");
        let file = root.join("options.txt");
        for i in 0..8 {
            std::fs::write(&file, format!("fov:{}\n", 60 + i)).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
            backup_file_rolling(&file).unwrap();
        }
        let dir = backup_dir_for(&file);
        let count = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(count, MAX_BACKUPS_PER_FILE);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_running_instance_and_protects_folders() {
        let root = make_temp_dir("running_folders");
        let synced_dir = root.join("synced");
        let inst_mc = root.join("instances/Run/.minecraft");
        std::fs::create_dir_all(synced_dir.join("saves/Shared")).unwrap();
        std::fs::write(synced_dir.join("saves/Shared/level.dat"), b"keep").unwrap();
        std::fs::create_dir_all(&inst_mc).unwrap();
        std::fs::write(inst_mc.join("options.txt"), "fov:70\n").unwrap();

        let targets = make_targets(&["options.txt"], &["saves"]);
        let mut run = make_inst("Run", &inst_mc);
        run.is_running = true;

        let report = apply_to_all_instances_raw(&targets, &synced_dir, &[run]);
        assert!(!report.skipped_running.is_empty());
        assert!(!inst_mc.join("saves").exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
