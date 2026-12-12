use std::{collections::HashSet, sync::Arc};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModProfileId(pub Uuid);

impl ModProfileId {
    pub const fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModProfileEntry {
    pub filename: Arc<str>,
    #[serde(default, skip_serializing_if = "crate::skip_if_none", deserialize_with = "crate::try_deserialize")]
    pub mod_id: Option<Arc<str>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModProfile {
    pub id: ModProfileId,
    pub name: Arc<str>,
    #[serde(default, deserialize_with = "try_deserialize_entries")]
    pub enabled_mods: Vec<ModProfileEntry>,
    #[serde(default, deserialize_with = "try_deserialize_entries")]
    pub disabled_mods: Vec<ModProfileEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModProfiles {
    #[serde(default, skip_serializing_if = "crate::skip_if_none", deserialize_with = "crate::try_deserialize")]
    pub active_profile: Option<ModProfileId>,
    #[serde(default, deserialize_with = "try_deserialize_profiles")]
    pub profiles: Vec<ModProfile>,
}

impl ModProfiles {
    pub fn find_profile(&self, id: ModProfileId) -> Option<&ModProfile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    pub fn find_profile_mut(&mut self, id: ModProfileId) -> Option<&mut ModProfile> {
        self.profiles.iter_mut().find(|profile| profile.id == id)
    }

    /// Normalizes profile names, drops invalid/duplicate entries, and ensures
    /// `active_profile` points to an existing profile.
    pub fn sanitize(&mut self) -> bool {
        let mut changed = false;
        let mut seen_ids = HashSet::new();
        let mut seen_names = HashSet::new();

        let original_len = self.profiles.len();
        self.profiles.retain_mut(|profile| {
            let trimmed = profile.name.trim();
            if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
                return false;
            }
            let lower_name = trimmed.to_ascii_lowercase();
            if trimmed.len() != profile.name.len() {
                profile.name = Arc::from(trimmed);
                changed = true;
            }
            if !seen_ids.insert(profile.id) {
                return false;
            }
            if !seen_names.insert(lower_name) {
                return false;
            }
            true
        });
        if self.profiles.len() != original_len {
            changed = true;
        }

        if let Some(active_id) = self.active_profile {
            if !self.profiles.iter().any(|profile| profile.id == active_id) {
                self.active_profile = None;
                changed = true;
            }
        }

        changed
    }
}

fn try_deserialize_profiles<'de, D>(deserializer: D) -> Result<Vec<ModProfile>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Array(items) = value else {
        return Ok(Vec::new());
    };

    let mut profiles = Vec::with_capacity(items.len());
    for item in items {
        if let Ok(profile) = ModProfile::deserialize(item) {
            profiles.push(profile);
        }
    }
    Ok(profiles)
}

fn try_deserialize_entries<'de, D>(deserializer: D) -> Result<Vec<ModProfileEntry>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Array(items) = value else {
        return Ok(Vec::new());
    };

    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        if let Ok(entry) = ModProfileEntry::deserialize(item) {
            if !entry.filename.trim().is_empty() {
                entries.push(entry);
            }
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_profiles_roundtrip_and_sanitize() {
        let id1 = ModProfileId::from_uuid(Uuid::from_u128(1));
        let id2 = ModProfileId::from_uuid(Uuid::from_u128(2));
        let mut profiles = ModProfiles {
            active_profile: Some(id1),
            profiles: vec![ModProfile {
                id: id1,
                name: "PvP".into(),
                enabled_mods: vec![ModProfileEntry {
                    filename: "sodium.jar".into(),
                    mod_id: Some("sodium".into()),
                }],
                disabled_mods: vec![ModProfileEntry {
                    filename: "litematica.jar".into(),
                    mod_id: Some("litematica".into()),
                }],
            }],
        };

        let json = serde_json::to_string(&profiles).unwrap();
        let mut parsed: ModProfiles = serde_json::from_str(&json).unwrap();
        assert!(!parsed.sanitize());
        assert_eq!(parsed, profiles);

        // Corrupted/dangling active_profile, empty name, and duplicate name get sanitized
        profiles.active_profile = Some(id2);
        profiles.profiles.push(ModProfile {
            id: id2,
            name: "   ".into(),
            enabled_mods: vec![],
            disabled_mods: vec![],
        });
        profiles.profiles.push(ModProfile {
            id: ModProfileId::from_uuid(Uuid::from_u128(3)),
            name: "pvp".into(),
            enabled_mods: vec![],
            disabled_mods: vec![],
        });
        assert!(profiles.sanitize());
        assert_eq!(profiles.active_profile, None);
        assert_eq!(profiles.profiles.len(), 1);
    }

    #[test]
    fn mod_profiles_handles_partially_corrupted_json() {
        let raw = r#"{
            "active_profile": "not-a-uuid",
            "profiles": [
                null,
                {"bad": true},
                {
                    "id": "00000000-0000-0000-0000-000000000001",
                    "name": "  Valid  ",
                    "enabled_mods": [123, {"filename": "sodium.jar", "mod_id": "sodium"}],
                    "disabled_mods": "wrong"
                }
            ]
        }"#;
        let mut parsed: ModProfiles = serde_json::from_str(raw).unwrap();
        assert!(parsed.sanitize());
        assert_eq!(parsed.active_profile, None);
        assert_eq!(parsed.profiles.len(), 1);
        assert_eq!(&*parsed.profiles[0].name, "Valid");
        assert_eq!(parsed.profiles[0].enabled_mods.len(), 1);
        assert!(parsed.profiles[0].disabled_mods.is_empty());
    }
}
