use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{
    instance::{ContentFolder, InstanceContentSummary, InstanceID},
    message::MessageToFrontend,
    safe_path::SafePath,
};
use schema::mod_profiles::{ModProfile, ModProfileEntry, ModProfileId, ModProfiles};
use uuid::Uuid;

use crate::{
    BackendState,
    fs::FolderChanges,
    instance::Instance,
    mod_metadata::ModMetadataManager,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskModFile {
    pub relative_path: SafePath,
    pub current_filename: Arc<str>,
    pub base_filename: Arc<str>,
    pub enabled: bool,
    pub mod_id: Option<Arc<str>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedModRename {
    pub from: SafePath,
    pub to: SafePath,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModRenameFailure {
    pub filename: Arc<str>,
    pub reason: String,
}

#[derive(Debug)]
pub struct ApplyModRenamesResult {
    pub changes: FolderChanges,
    pub renamed_count: usize,
    pub failures: Vec<ModRenameFailure>,
}

impl Default for ApplyModRenamesResult {
    fn default() -> Self {
        Self {
            changes: FolderChanges::no_changes(),
            renamed_count: 0,
            failures: Vec::new(),
        }
    }
}

pub fn validate_profile_name(
    raw_name: &str,
    existing_profiles: &[ModProfile],
    ignore_profile_id: Option<ModProfileId>,
) -> Result<Arc<str>, &'static str> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return Err("Profile name cannot be empty");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Profile name contains invalid characters");
    }
    if existing_profiles.iter().any(|profile| {
        Some(profile.id) != ignore_profile_id && profile.name.trim().eq_ignore_ascii_case(trimmed)
    }) {
        return Err("A mod profile with that name already exists");
    }
    Ok(Arc::from(trimmed))
}

pub fn get_editable_mods_dir(instance: &Instance) -> PathBuf {
    if instance.frozen_mods_folder {
        instance.root_path.join("original_mods")
    } else {
        instance.content_state[ContentFolder::Mods].path.to_path_buf()
    }
}

fn parse_mod_jar_filename(file_name: &str) -> Option<(bool, &str)> {
    if file_name.starts_with(".pandora.") {
        return None;
    }
    if file_name.ends_with(".jar") {
        Some((true, file_name))
    } else if let Some(base) = file_name.strip_suffix(".disabled")
        && base.ends_with(".jar")
    {
        Some((false, base))
    } else {
        None
    }
}

pub fn scan_disk_mods(
    mods_dir: &Path,
    mod_metadata_manager: Option<&Arc<ModMetadataManager>>,
    cached_summaries: Option<&[InstanceContentSummary]>,
) -> Vec<DiskModFile> {
    let Ok(directory) = std::fs::read_dir(mods_dir) else {
        return Vec::new();
    };

    let mut mods = Vec::new();
    for entry in directory {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        let Some((enabled, base_filename)) = parse_mod_jar_filename(file_name) else {
            continue;
        };
        let Some(relative_path) = SafePath::new(file_name) else {
            continue;
        };

        let cached_entry = cached_summaries.and_then(|summaries| {
            summaries.iter().find(|s| s.relative_path == relative_path)
        });

        let mod_id = if let Some(entry) = cached_entry {
            entry.content_summary.id.clone()
        } else if let Some(manager) = mod_metadata_manager
            && let Ok(mut file) = std::fs::File::open(&path)
        {
            let metadata = file.metadata().ok();
            manager.get_file(&mut file, metadata, path.extension()).id.clone()
        } else {
            None
        };

        mods.push(DiskModFile {
            relative_path,
            current_filename: Arc::from(file_name),
            base_filename: Arc::from(base_filename),
            enabled,
            mod_id,
        });
    }

    mods.sort_by(|a, b| a.current_filename.cmp(&b.current_filename));
    mods
}

pub fn build_profile_entries_from_disk(disk_mods: &[DiskModFile]) -> (Vec<ModProfileEntry>, Vec<ModProfileEntry>) {
    let mut enabled_mods = Vec::new();
    let mut disabled_mods = Vec::new();

    for disk_mod in disk_mods {
        let entry = ModProfileEntry {
            filename: Arc::clone(&disk_mod.base_filename),
            mod_id: disk_mod.mod_id.clone(),
        };
        if disk_mod.enabled {
            enabled_mods.push(entry);
        } else {
            disabled_mods.push(entry);
        }
    }

    enabled_mods.sort_by(|a, b| a.filename.cmp(&b.filename));
    disabled_mods.sort_by(|a, b| a.filename.cmp(&b.filename));
    (enabled_mods, disabled_mods)
}

pub fn compute_profile_renames(
    disk_mods: &[DiskModFile],
    target: Option<&ModProfile>,
) -> Vec<PlannedModRename> {
    let Some(profile) = target else {
        return disk_mods
            .iter()
            .filter(|m| !m.enabled)
            .map(|m| PlannedModRename {
                from: m.relative_path.clone(),
                to: m.relative_path.with_toggled_extension("disabled"),
            })
            .collect();
    };

    let disabled_exact: HashSet<&str> = profile.disabled_mods.iter().map(|e| &*e.filename).collect();
    let enabled_exact: HashSet<&str> = profile.enabled_mods.iter().map(|e| &*e.filename).collect();

    let disabled_lower: HashSet<String> = profile
        .disabled_mods
        .iter()
        .map(|e| e.filename.to_ascii_lowercase())
        .collect();
    let enabled_lower: HashSet<String> = profile
        .enabled_mods
        .iter()
        .map(|e| e.filename.to_ascii_lowercase())
        .collect();

    let disabled_mod_ids: HashSet<&str> = profile
        .disabled_mods
        .iter()
        .filter_map(|e| e.mod_id.as_deref())
        .collect();
    let enabled_mod_ids: HashSet<&str> = profile
        .enabled_mods
        .iter()
        .filter_map(|e| e.mod_id.as_deref())
        .collect();

    let mut renames = Vec::new();
    for disk_mod in disk_mods {
        let in_disabled_exact = disabled_exact.contains(&*disk_mod.base_filename);
        let in_enabled_exact = enabled_exact.contains(&*disk_mod.base_filename);

        let desired = if in_disabled_exact && !in_enabled_exact {
            Some(false)
        } else if in_enabled_exact && !in_disabled_exact {
            Some(true)
        } else if in_disabled_exact && in_enabled_exact {
            None
        } else {
            let lower = disk_mod.base_filename.to_ascii_lowercase();
            let in_disabled_lower = disabled_lower.contains(&lower);
            let in_enabled_lower = enabled_lower.contains(&lower);

            if in_disabled_lower && !in_enabled_lower {
                Some(false)
            } else if in_enabled_lower && !in_disabled_lower {
                Some(true)
            } else if in_disabled_lower && in_enabled_lower {
                None
            } else if let Some(mod_id) = disk_mod.mod_id.as_deref() {
                match (enabled_mod_ids.contains(mod_id), disabled_mod_ids.contains(mod_id)) {
                    (true, false) => Some(true),
                    (false, true) => Some(false),
                    _ => None,
                }
            } else {
                None
            }
        };

        if let Some(want_enabled) = desired
            && want_enabled != disk_mod.enabled
        {
            renames.push(PlannedModRename {
                from: disk_mod.relative_path.clone(),
                to: disk_mod.relative_path.with_toggled_extension("disabled"),
            });
        }
    }

    renames
}

pub fn apply_mod_renames(mods_dir: &Path, renames: Vec<PlannedModRename>) -> ApplyModRenamesResult {
    let mut result = ApplyModRenamesResult::default();

    for plan in renames {
        let src_path = plan.from.to_path(mods_dir);
        let dst_path = plan.to.to_path(mods_dir);

        if std::fs::symlink_metadata(&dst_path).is_ok() {
            let reason = format!("destination '{}' already exists", plan.to.as_str());
            log::warn!("Skipping mod toggle '{}': {}", plan.from.as_str(), reason);
            result.failures.push(ModRenameFailure {
                filename: Arc::from(plan.from.as_str()),
                reason,
            });
            continue;
        }

        match std::fs::rename(&src_path, &dst_path) {
            Ok(()) => {
                result.renamed_count += 1;
                result.changes.dirty_path(plan.from);
                result.changes.dirty_path(plan.to);
            },
            Err(err) => {
                log::warn!("Failed to rename mod '{}' -> '{}': {}", plan.from.as_str(), plan.to.as_str(), err);
                result.failures.push(ModRenameFailure {
                    filename: Arc::from(plan.from.as_str()),
                    reason: err.to_string(),
                });
            },
        }
    }

    result
}

fn format_rename_failures(action: &str, failures: &[ModRenameFailure]) -> String {
    if failures.len() == 1 {
        let failure = &failures[0];
        format!("{action}: could not rename '{}' ({})", failure.filename, failure.reason)
    } else {
        let first = &failures[0];
        format!(
            "{action}: could not rename {} mod(s), e.g. '{}' ({})",
            failures.len(),
            first.filename,
            first.reason
        )
    }
}

pub fn sanitize_instance_mod_profiles(instance: &mut Instance) -> ModProfiles {
    let mut sanitized = instance.mod_profiles.get().clone();
    if sanitized.sanitize() {
        instance.mod_profiles.modify(|profiles| {
            *profiles = sanitized.clone();
        });
    }
    sanitized
}

impl BackendState {
    pub fn load_mod_profiles(&self, id: InstanceID) {
        let profiles = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                return;
            };
            sanitize_instance_mod_profiles(instance)
        };

        self.send.send(MessageToFrontend::ModProfilesUpdated { id, profiles });
    }

    pub async fn create_mod_profile(self: Arc<Self>, id: InstanceID, name: Arc<str>) {
        let profile_lock = {
            let instance_state = self.instance_state.read();
            let Some(instance) = instance_state.instances.get(id) else {
                self.send.send_error("Can't create mod profile, unknown instance");
                return;
            };
            Arc::clone(&instance.mod_profile_lock)
        };
        let _guard = profile_lock.lock().await;

        let (mods_dir, cached_summaries, validated_name) = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                self.send.send_error("Can't create mod profile, unknown instance");
                return;
            };

            let current = sanitize_instance_mod_profiles(instance);
            let validated_name = match validate_profile_name(&name, &current.profiles, None) {
                Ok(validated) => validated,
                Err(err) => {
                    self.send.send_error(err);
                    self.send.send(MessageToFrontend::ModProfilesUpdated {
                        id,
                        profiles: current,
                    });
                    return;
                },
            };

            let mods_dir = get_editable_mods_dir(instance);
            let cached_summaries = instance.content_state[ContentFolder::Mods].summaries().cloned();
            (mods_dir, cached_summaries, validated_name)
        };

        let mod_metadata_manager = Arc::clone(&self.mod_metadata_manager);
        let (enabled_mods, disabled_mods) = tokio::task::spawn_blocking(move || {
            let disk_mods = scan_disk_mods(&mods_dir, Some(&mod_metadata_manager), cached_summaries.as_deref());
            build_profile_entries_from_disk(&disk_mods)
        })
        .await
        .unwrap_or_default();

        let updated_profiles = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                return;
            };

            let current = sanitize_instance_mod_profiles(instance);
            let validated_name = match validate_profile_name(&validated_name, &current.profiles, None) {
                Ok(validated) => validated,
                Err(err) => {
                    self.send.send_error(err);
                    self.send.send(MessageToFrontend::ModProfilesUpdated {
                        id,
                        profiles: current,
                    });
                    return;
                },
            };

            let profile_id = ModProfileId::from_uuid(Uuid::new_v4());
            let new_profile = ModProfile {
                id: profile_id,
                name: validated_name,
                enabled_mods,
                disabled_mods,
            };

            instance.mod_profiles.modify(|profiles| {
                profiles.sanitize();
                profiles.profiles.push(new_profile);
                profiles.active_profile = Some(profile_id);
            });
            instance.mod_profiles.get().clone()
        };

        self.send.send(MessageToFrontend::ModProfilesUpdated {
            id,
            profiles: updated_profiles,
        });
    }

    pub async fn delete_mod_profile(self: Arc<Self>, id: InstanceID, profile_id: ModProfileId) {
        let profile_lock = {
            let instance_state = self.instance_state.read();
            let Some(instance) = instance_state.instances.get(id) else {
                self.send.send_error("Can't delete mod profile, unknown instance");
                return;
            };
            Arc::clone(&instance.mod_profile_lock)
        };
        let _guard = profile_lock.lock().await;

        let updated_profiles = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                self.send.send_error("Can't delete mod profile, unknown instance");
                return;
            };

            let current = sanitize_instance_mod_profiles(instance);
            if !current.profiles.iter().any(|p| p.id == profile_id) {
                self.send.send_error("Mod profile not found");
                self.send.send(MessageToFrontend::ModProfilesUpdated {
                    id,
                    profiles: current,
                });
                return;
            }

            instance.mod_profiles.modify(|profiles| {
                profiles.profiles.retain(|p| p.id != profile_id);
                if profiles.active_profile == Some(profile_id) {
                    profiles.active_profile = None;
                }
                profiles.sanitize();
            });
            instance.mod_profiles.get().clone()
        };

        self.send.send(MessageToFrontend::ModProfilesUpdated {
            id,
            profiles: updated_profiles,
        });
    }

    pub async fn rename_mod_profile(self: Arc<Self>, id: InstanceID, profile_id: ModProfileId, name: Arc<str>) {
        let profile_lock = {
            let instance_state = self.instance_state.read();
            let Some(instance) = instance_state.instances.get(id) else {
                self.send.send_error("Can't rename mod profile, unknown instance");
                return;
            };
            Arc::clone(&instance.mod_profile_lock)
        };
        let _guard = profile_lock.lock().await;

        let updated_profiles = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                self.send.send_error("Can't rename mod profile, unknown instance");
                return;
            };

            let current = sanitize_instance_mod_profiles(instance);
            if !current.profiles.iter().any(|p| p.id == profile_id) {
                self.send.send_error("Mod profile not found");
                self.send.send(MessageToFrontend::ModProfilesUpdated {
                    id,
                    profiles: current,
                });
                return;
            }

            let validated_name = match validate_profile_name(&name, &current.profiles, Some(profile_id)) {
                Ok(validated) => validated,
                Err(err) => {
                    self.send.send_error(err);
                    self.send.send(MessageToFrontend::ModProfilesUpdated {
                        id,
                        profiles: current,
                    });
                    return;
                },
            };

            instance.mod_profiles.modify(|profiles| {
                if let Some(profile) = profiles.find_profile_mut(profile_id) {
                    profile.name = validated_name;
                }
                profiles.sanitize();
            });
            instance.mod_profiles.get().clone()
        };

        self.send.send(MessageToFrontend::ModProfilesUpdated {
            id,
            profiles: updated_profiles,
        });
    }

    pub async fn activate_mod_profile(self: Arc<Self>, id: InstanceID, profile_id: Option<ModProfileId>) {
        let profile_lock = {
            let instance_state = self.instance_state.read();
            let Some(instance) = instance_state.instances.get(id) else {
                self.send.send_error("Can't activate mod profile, unknown instance");
                return;
            };
            Arc::clone(&instance.mod_profile_lock)
        };
        let _guard = profile_lock.lock().await;

        let (mods_dir, cached_summaries, target_profile) = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                self.send.send_error("Can't activate mod profile, unknown instance");
                return;
            };

            let current = sanitize_instance_mod_profiles(instance);
            let target_profile = if let Some(pid) = profile_id {
                let Some(found) = current.find_profile(pid).cloned() else {
                    self.send.send_error("Mod profile not found");
                    self.send.send(MessageToFrontend::ModProfilesUpdated {
                        id,
                        profiles: current,
                    });
                    return;
                };
                Some(found)
            } else {
                None
            };

            let mods_dir = get_editable_mods_dir(instance);
            let cached_summaries = instance.content_state[ContentFolder::Mods].summaries().cloned();
            (mods_dir, cached_summaries, target_profile)
        };

        let mod_metadata_manager = Arc::clone(&self.mod_metadata_manager);
        let apply_result = tokio::task::spawn_blocking(move || {
            let disk_mods = scan_disk_mods(&mods_dir, Some(&mod_metadata_manager), cached_summaries.as_deref());
            let renames = compute_profile_renames(&disk_mods, target_profile.as_ref());
            apply_mod_renames(&mods_dir, renames)
        })
        .await
        .unwrap_or_default();

        let should_force_reload = !apply_result.changes.is_empty() || !apply_result.failures.is_empty();
        let (updated_profiles, trigger_load) = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                return;
            };

            let has_failures = !apply_result.failures.is_empty();
            instance.mod_profiles.modify(|profiles| {
                profiles.sanitize();
                profiles.active_profile = if has_failures {
                    None
                } else if let Some(pid) = profile_id && profiles.find_profile(pid).is_some() {
                    Some(pid)
                } else {
                    None
                };
            });

            if !apply_result.changes.is_empty() {
                instance.mark_content_dirty(&self, ContentFolder::Mods, apply_result.changes, true);
            } else if has_failures {
                instance.mark_content_dirty(&self, ContentFolder::Mods, FolderChanges::all_dirty(), true);
            }

            let trigger_load = should_force_reload && instance.content_state[ContentFolder::Mods].load_state.should_load();
            (instance.mod_profiles.get().clone(), trigger_load)
        };

        if trigger_load {
            tokio::task::spawn(Instance::load_content(self.clone(), id, ContentFolder::Mods));
        }

        self.send.send(MessageToFrontend::ModProfilesUpdated {
            id,
            profiles: updated_profiles,
        });

        if !apply_result.failures.is_empty() {
            let action = if profile_id.is_some() {
                "Failed to apply mod profile cleanly"
            } else {
                "Failed to enable all mods cleanly"
            };
            self.send.send_error(format_rename_failures(action, &apply_result.failures));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistent::Persistent;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pandora_mod_profiles_{}_{}", name, Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_dummy_file(path: &Path) {
        std::fs::write(path, b"dummy").unwrap();
    }

    #[test]
    fn validates_empty_and_duplicate_profile_names() {
        let id1 = ModProfileId::from_uuid(Uuid::from_u128(1));
        let id2 = ModProfileId::from_uuid(Uuid::from_u128(2));
        let existing = vec![ModProfile {
            id: id1,
            name: "PvP".into(),
            enabled_mods: vec![],
            disabled_mods: vec![],
        }];

        assert!(validate_profile_name("", &existing, None).is_err());
        assert!(validate_profile_name("   \t ", &existing, None).is_err());
        assert!(validate_profile_name("PvP", &existing, None).is_err());
        assert!(validate_profile_name("pvp", &existing, None).is_err());
        assert!(validate_profile_name(" pVp ", &existing, None).is_err());
        assert!(validate_profile_name("PvP\n", &existing, None).is_err());

        // Renaming same profile with different case is allowed
        assert_eq!(&*validate_profile_name("  pvp ", &existing, Some(id1)).unwrap(), "pvp");
        // Renaming another profile to colliding name is rejected
        assert!(validate_profile_name("pvp", &existing, Some(id2)).is_err());
        // Valid new name trims whitespace
        assert_eq!(&*validate_profile_name("  Building  ", &existing, None).unwrap(), "Building");
    }

    #[test]
    fn activate_profile_and_reset_toggle_files_safely() {
        let dir = temp_test_dir("activate_reset");
        write_dummy_file(&dir.join("sodium.jar"));
        write_dummy_file(&dir.join("iris.jar"));
        write_dummy_file(&dir.join("litematica.jar.disabled"));
        write_dummy_file(&dir.join("notes.txt"));
        write_dummy_file(&dir.join(".pandora.meta"));

        let disk_mods = scan_disk_mods(&dir, None, None);
        let (enabled, disabled) = build_profile_entries_from_disk(&disk_mods);
        let profile = ModProfile {
            id: ModProfileId::from_uuid(Uuid::from_u128(10)),
            name: "Opti".into(),
            enabled_mods: enabled,
            disabled_mods: disabled,
        };

        // Reset to all mods enables litematica.jar.disabled -> litematica.jar
        let reset_renames = compute_profile_renames(&disk_mods, None);
        let reset_res = apply_mod_renames(&dir, reset_renames);
        assert!(reset_res.failures.is_empty());
        assert_eq!(reset_res.renamed_count, 1);
        assert!(dir.join("litematica.jar").exists());
        assert!(!dir.join("litematica.jar.disabled").exists());
        assert!(dir.join("notes.txt").exists());
        assert!(dir.join(".pandora.meta").exists());

        // Re-activating profile disables litematica.jar -> litematica.jar.disabled
        let disk_mods_after_reset = scan_disk_mods(&dir, None, None);
        let renames = compute_profile_renames(&disk_mods_after_reset, Some(&profile));
        let res = apply_mod_renames(&dir, renames);
        assert!(res.failures.is_empty());
        assert_eq!(res.renamed_count, 1);
        assert!(!dir.join("litematica.jar").exists());
        assert!(dir.join("litematica.jar.disabled").exists());
        assert!(dir.join("sodium.jar").exists());
        assert!(dir.join("iris.jar").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handles_missing_updated_and_newly_added_mods() {
        let dir = temp_test_dir("missing_updated_new");
        // Missing mod: "removed-mod.jar" is in profile, not on disk.
        // Updated mod: "sodium-0.5.jar" -> "sodium-0.6.jar" (same mod_id = "sodium").
        // Newly added mod: "brand-new.jar" (not in profile at all).
        write_dummy_file(&dir.join("sodium-0.6.jar"));
        write_dummy_file(&dir.join("iris-1.8.jar.disabled"));
        write_dummy_file(&dir.join("brand-new.jar"));
        write_dummy_file(&dir.join("brand-new-disabled.jar.disabled"));

        let disk_mods = vec![
            DiskModFile {
                relative_path: SafePath::new("sodium-0.6.jar").unwrap(),
                current_filename: "sodium-0.6.jar".into(),
                base_filename: "sodium-0.6.jar".into(),
                enabled: true,
                mod_id: Some("sodium".into()),
            },
            DiskModFile {
                relative_path: SafePath::new("iris-1.8.jar.disabled").unwrap(),
                current_filename: "iris-1.8.jar.disabled".into(),
                base_filename: "iris-1.8.jar".into(),
                enabled: false,
                mod_id: Some("iris".into()),
            },
            DiskModFile {
                relative_path: SafePath::new("brand-new.jar").unwrap(),
                current_filename: "brand-new.jar".into(),
                base_filename: "brand-new.jar".into(),
                enabled: true,
                mod_id: Some("brandnew".into()),
            },
            DiskModFile {
                relative_path: SafePath::new("brand-new-disabled.jar.disabled").unwrap(),
                current_filename: "brand-new-disabled.jar.disabled".into(),
                base_filename: "brand-new-disabled.jar".into(),
                enabled: false,
                mod_id: Some("brandnewdisabled".into()),
            },
        ];

        let profile = ModProfile {
            id: ModProfileId::from_uuid(Uuid::from_u128(11)),
            name: "Test".into(),
            enabled_mods: vec![
                ModProfileEntry {
                    filename: "iris-1.7.jar".into(),
                    mod_id: Some("iris".into()),
                },
                ModProfileEntry {
                    filename: "removed-mod.jar".into(),
                    mod_id: Some("removed".into()),
                },
            ],
            disabled_mods: vec![ModProfileEntry {
                filename: "sodium-0.5.jar".into(),
                mod_id: Some("sodium".into()),
            }],
        };

        let renames = compute_profile_renames(&disk_mods, Some(&profile));
        let res = apply_mod_renames(&dir, renames);
        assert!(res.failures.is_empty());
        assert_eq!(res.renamed_count, 2);

        // Updated mods followed mod_id rule:
        assert!(dir.join("sodium-0.6.jar.disabled").exists());
        assert!(!dir.join("sodium-0.6.jar").exists());
        assert!(dir.join("iris-1.8.jar").exists());
        assert!(!dir.join("iris-1.8.jar.disabled").exists());
        // Newly added mods stayed untouched:
        assert!(dir.join("brand-new.jar").exists());
        assert!(dir.join("brand-new-disabled.jar.disabled").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn conflicting_jar_and_disabled_file_never_overwrites() {
        let dir = temp_test_dir("conflict");
        std::fs::write(dir.join("conflict.jar"), b"enabled-version").unwrap();
        std::fs::write(dir.join("conflict.jar.disabled"), b"disabled-version").unwrap();
        std::fs::write(dir.join("normal.jar.disabled"), b"normal").unwrap();

        let disk_mods = scan_disk_mods(&dir, None, None);
        let renames = compute_profile_renames(&disk_mods, None);
        let res = apply_mod_renames(&dir, renames);

        assert_eq!(res.renamed_count, 1);
        assert_eq!(res.failures.len(), 1);
        assert_eq!(&*res.failures[0].filename, "conflict.jar.disabled");
        assert_eq!(std::fs::read(dir.join("conflict.jar")).unwrap(), b"enabled-version");
        assert_eq!(std::fs::read(dir.join("conflict.jar.disabled")).unwrap(), b"disabled-version");
        assert!(dir.join("normal.jar").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn locked_file_fails_gracefully_without_blocking_other_mods() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = temp_test_dir("locked_win");
        write_dummy_file(&dir.join("locked.jar"));
        write_dummy_file(&dir.join("unlocked.jar"));

        // Hold exclusive lock (share_mode = 0) simulating a running JVM lock on Windows.
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join("locked.jar"))
            .unwrap();

        let disk_mods = scan_disk_mods(&dir, None, None);
        let profile = ModProfile {
            id: ModProfileId::from_uuid(Uuid::from_u128(12)),
            name: "DisableAll".into(),
            enabled_mods: vec![],
            disabled_mods: vec![
                ModProfileEntry { filename: "locked.jar".into(), mod_id: None },
                ModProfileEntry { filename: "unlocked.jar".into(), mod_id: None },
            ],
        };

        let renames = compute_profile_renames(&disk_mods, Some(&profile));
        let res = apply_mod_renames(&dir, renames);
        assert_eq!(res.renamed_count, 1);
        assert_eq!(res.failures.len(), 1);
        assert_eq!(&*res.failures[0].filename, "locked.jar");
        assert!(dir.join("locked.jar").exists());
        assert!(dir.join("unlocked.jar.disabled").exists());

        drop(_lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persistent_handles_missing_corrupted_and_restart_reload() {
        let dir = temp_test_dir("persistent");
        let path: Arc<Path> = dir.join("mod_profiles_v1.json").into();

        // Missing file -> empty defaults
        let mut missing: Persistent<ModProfiles> = Persistent::load(Arc::clone(&path));
        assert!(missing.get().profiles.is_empty());
        assert_eq!(missing.get().active_profile, None);

        // Corrupted file -> falls back to empty defaults without crashing
        std::fs::write(&path, b"{ invalid json !!!").unwrap();
        let mut corrupted: Persistent<ModProfiles> = Persistent::load(Arc::clone(&path));
        assert!(corrupted.get().profiles.is_empty());

        // Saving persists across reload (simulated restart)
        let id = ModProfileId::from_uuid(Uuid::from_u128(99));
        corrupted.modify(|profiles| {
            profiles.profiles.push(ModProfile {
                id,
                name: "Survival".into(),
                enabled_mods: vec![ModProfileEntry {
                    filename: "sodium.jar".into(),
                    mod_id: Some("sodium".into()),
                }],
                disabled_mods: vec![],
            });
            profiles.active_profile = Some(id);
        });

        let mut reloaded: Persistent<ModProfiles> = Persistent::load(Arc::clone(&path));
        assert_eq!(reloaded.get().active_profile, Some(id));
        assert_eq!(reloaded.get().profiles.len(), 1);
        assert_eq!(&*reloaded.get().profiles[0].name, "Survival");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
