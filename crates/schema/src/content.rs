use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentSource {
    #[default]
    Manual,
    ModrinthUnknown,
    ModrinthProject {
        project_id: Arc<str>
    },
    CurseforgeProject {
        project_id: u32,
    }
}

impl ContentSource {
    pub fn can_be_replaced(&self) -> bool {
        match self {
            ContentSource::Manual => true,
            ContentSource::ModrinthUnknown => true,
            ContentSource::ModrinthProject { .. } => false,
            ContentSource::CurseforgeProject { .. } => false,
        }
    }

    pub fn should_replace_with(&self, other: &ContentSource) -> bool {
        match self {
            ContentSource::Manual => true,
            ContentSource::ModrinthUnknown => matches!(other, ContentSource::ModrinthProject { .. }),
            ContentSource::ModrinthProject { .. } => false,
            ContentSource::CurseforgeProject { .. } => false,
        }
    }

    pub fn is_known(&self) -> bool {
        matches!(
            self,
            ContentSource::ModrinthProject { .. } | ContentSource::CurseforgeProject { .. }
        )
    }
}

/// User-confirmed source and optional version/file link for a specific jar hash within an instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedModSource {
    pub source: ContentSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<Arc<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<u32>,
}

impl SavedModSource {
    pub fn manual() -> Self {
        Self {
            source: ContentSource::Manual,
            version_id: None,
            file_id: None,
        }
    }

    pub fn modrinth(project_id: Arc<str>, version_id: Option<Arc<str>>) -> Self {
        Self {
            source: ContentSource::ModrinthProject { project_id },
            version_id,
            file_id: None,
        }
    }

    pub fn curseforge(project_id: u32, file_id: Option<u32>) -> Self {
        Self {
            source: ContentSource::CurseforgeProject { project_id },
            version_id: None,
            file_id,
        }
    }
}

/// Per-instance source overrides persisted alongside the instance configuration.
///
/// Entries are keyed by the lowercase SHA-1 hex digest of the mod file contents, so
/// enabling/disabling a mod by renaming between `.jar` and `.jar.disabled` preserves
/// its chosen source automatically. Storing `ContentSource::Manual` explicitly overrides
/// any global source for this instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceModSources {
    #[serde(default)]
    pub by_sha1: BTreeMap<String, SavedModSource>,
}

impl InstanceModSources {
    pub fn hash_key(hash: &[u8; 20]) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(40);
        for byte in hash {
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    pub fn get_by_hash(&self, hash: &[u8; 20]) -> Option<&SavedModSource> {
        self.by_sha1.get(&Self::hash_key(hash))
    }

    pub fn set_by_hash(&mut self, hash: &[u8; 20], saved: SavedModSource) {
        self.by_sha1.insert(Self::hash_key(hash), saved);
    }

    pub fn remove_by_hash(&mut self, hash: &[u8; 20]) -> Option<SavedModSource> {
        self.by_sha1.remove(&Self::hash_key(hash))
    }

    pub fn resolve(&self, hash: &[u8; 20], global: &ContentSource) -> ContentSource {
        self.get_by_hash(hash)
            .map(|saved| saved.source.clone())
            .unwrap_or_else(|| global.clone())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentInstallReason {
    Standalone,
    Dependency,
    Modpack,
    Update,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hash(byte: u8) -> [u8; 20] {
        [byte; 20]
    }

    #[test]
    fn save_override_and_clear_mod_source() {
        let mut sources = InstanceModSources::default();
        let hash = sample_hash(0xab);

        // Falls back to global source when no override exists
        let global_mr = ContentSource::ModrinthProject { project_id: "global-id".into() };
        assert_eq!(sources.resolve(&hash, &global_mr), global_mr);

        // Override with CurseForge project and file link
        sources.set_by_hash(&hash, SavedModSource::curseforge(12345, Some(67890)));
        let saved = sources.get_by_hash(&hash).unwrap();
        assert_eq!(saved.source, ContentSource::CurseforgeProject { project_id: 12345 });
        assert_eq!(saved.file_id, Some(67890));
        assert_eq!(sources.resolve(&hash, &global_mr), ContentSource::CurseforgeProject { project_id: 12345 });

        // Explicitly clear to Manual overrides global source
        sources.set_by_hash(&hash, SavedModSource::manual());
        assert_eq!(sources.resolve(&hash, &global_mr), ContentSource::Manual);

        // Removing override falls back to global source again
        sources.remove_by_hash(&hash);
        assert_eq!(sources.resolve(&hash, &global_mr), global_mr);
    }

    #[test]
    fn roundtrip_serialization_persists_version_links() {
        let mut sources = InstanceModSources::default();
        let hash_mr = sample_hash(0x01);
        let hash_cf = sample_hash(0x02);
        sources.set_by_hash(&hash_mr, SavedModSource::modrinth("sodium".into(), Some("ver-1".into())));
        sources.set_by_hash(&hash_cf, SavedModSource::curseforge(394468, Some(555)));

        let json = serde_json::to_string(&sources).unwrap();
        let decoded: InstanceModSources = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, sources);
    }
}
