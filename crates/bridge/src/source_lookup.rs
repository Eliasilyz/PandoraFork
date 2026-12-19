use std::sync::Arc;

use schema::content::ContentSource;

use crate::instance::InstanceContentID;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourcePlatform {
    Modrinth,
    Curseforge,
}

impl SourcePlatform {
    pub fn display_name(self) -> &'static str {
        match self {
            SourcePlatform::Modrinth => "Modrinth",
            SourcePlatform::Curseforge => "CurseForge",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceMatchKind {
    ExactHash,
    PossibleMatch,
}

#[derive(Debug, Clone)]
pub struct ModSourceCandidate {
    pub platform: SourcePlatform,
    pub project_id: Arc<str>,
    pub curseforge_project_id: Option<u32>,
    pub version_id: Option<Arc<str>>,
    pub file_id: Option<u32>,
    pub name: Arc<str>,
    pub author: Arc<str>,
    pub icon_url: Option<Arc<str>>,
    pub project_url: Arc<str>,
    pub match_kind: SourceMatchKind,
    pub compatible: bool,
    pub disabled_third_party_downloads: bool,
    pub downloads: u64,
}

impl ModSourceCandidate {
    pub fn to_content_source(&self) -> ContentSource {
        match self.platform {
            SourcePlatform::Modrinth => ContentSource::ModrinthProject {
                project_id: self.project_id.clone(),
            },
            SourcePlatform::Curseforge => {
                let id = self
                    .curseforge_project_id
                    .or_else(|| self.project_id.parse::<u32>().ok())
                    .unwrap_or(0);
                ContentSource::CurseforgeProject { project_id: id }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ModSourceLookupResponse {
    pub candidates: Vec<ModSourceCandidate>,
    pub curseforge_available: bool,
    pub curseforge_unavailable_reason: Option<Arc<str>>,
    pub used_query: Option<Arc<str>>,
    pub warnings: Vec<Arc<str>>,
    pub error: Option<Arc<str>>,
}

#[derive(Debug, Clone)]
pub struct BulkUnknownModEntry {
    pub content_id: InstanceContentID,
    pub filename_hash: u64,
    pub hash: [u8; 20],
    pub display_name: Arc<str>,
    pub filename: Arc<str>,
    pub mod_id: Option<Arc<str>>,
    pub matched: Option<ModSourceCandidate>,
}

#[derive(Debug, Clone, Default)]
pub struct BulkSourceScanResponse {
    pub entries: Vec<BulkUnknownModEntry>,
    pub curseforge_available: bool,
    pub curseforge_unavailable_reason: Option<Arc<str>>,
    pub warnings: Vec<Arc<str>>,
    pub error: Option<Arc<str>>,
}

#[derive(Debug, Clone)]
pub struct ModSourceUpdate {
    pub hash: [u8; 20],
    pub source: ContentSource,
    pub version_id: Option<Arc<str>>,
    pub file_id: Option<u32>,
}
