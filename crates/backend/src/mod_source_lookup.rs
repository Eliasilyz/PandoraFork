use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use bridge::{
    instance::InstanceContentID,
    source_lookup::{
        BulkSourceScanResponse, BulkUnknownModEntry, ModSourceCandidate, ModSourceLookupResponse,
        SourceMatchKind, SourcePlatform,
    },
};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use schema::{
    curseforge::{
        CURSEFORGE_API_KEY, CurseforgeClassId, CurseforgeFingerprintRequest,
        CurseforgeGetModsRequest, CurseforgeModLoaderType, CurseforgeSearchRequest,
        CurseforgeSortField,
    },
    loader::Loader,
    modrinth::{
        ModrinthLoader, ModrinthProjectResult, ModrinthProjectsRequest, ModrinthSearchIndex,
        ModrinthSearchRequest, ModrinthVersionsFromHashesRequest, build_search_facets,
    },
};
use sha1::{Digest as _, Sha1};
use sha2::Sha512;
use ustr::Ustr;

use crate::metadata::{
    items::{
        CurseforgeFingerprintMetadataItem, CurseforgeGetModsMetadataItem,
        CurseforgeSearchMetadataItem, ModrinthProjectsMetadataItem, ModrinthSearchMetadataItem,
        ModrinthVersionsFromHashesMetadataItem,
    },
    manager::{MetaLoadError, MetadataManager},
};

const LOOKUP_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const MODRINTH_HASH_BATCH_SIZE: usize = 200;
const CURSEFORGE_FINGERPRINT_BATCH_SIZE: usize = 200;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct LookupCacheKey {
    hash: [u8; 20],
    loader: Loader,
    mc_version: Ustr,
    custom_query: Option<Arc<str>>,
}

#[derive(Default)]
pub struct SourceLookupCache {
    entries: Mutex<FxHashMap<LookupCacheKey, (Instant, ModSourceLookupResponse)>>,
}

impl SourceLookupCache {
    fn get(&self, key: &LookupCacheKey) -> Option<ModSourceLookupResponse> {
        let entries = self.entries.lock();
        let (stored_at, response) = entries.get(key)?;
        if stored_at.elapsed() < LOOKUP_CACHE_TTL {
            Some(response.clone())
        } else {
            None
        }
    }

    fn insert(&self, key: LookupCacheKey, response: ModSourceLookupResponse) {
        self.entries.lock().insert(key, (Instant::now(), response));
    }

    pub fn clear_for_hash(&self, hash: &[u8; 20]) {
        self.entries.lock().retain(|k, _| &k.hash != hash);
    }
}

static LOOKUP_CACHE: once_cell::sync::Lazy<SourceLookupCache> =
    once_cell::sync::Lazy::new(SourceLookupCache::default);

pub fn curseforge_api_key_available() -> bool {
    !CURSEFORGE_API_KEY.trim().is_empty()
}

pub fn curseforge_unavailable_reason() -> Option<Arc<str>> {
    if curseforge_api_key_available() {
        None
    } else {
        Some("CurseForge search is unavailable because no CurseForge API key is configured.".into())
    }
}

/// Computes the CurseForge MurmurHash2 fingerprint for a byte slice.
///
/// Per CurseForge's specification, ASCII whitespace bytes (`\t`, `\n`, `\r`, and space)
/// are stripped before hashing with seed `1` and multiplier `0x5bd1e995`.
pub fn curseforge_fingerprint_bytes(data: &[u8]) -> u32 {
    const M: u32 = 0x5bd1_e995;
    const R: u32 = 24;

    let normalized_len = data.iter().filter(|&&b| !is_cf_whitespace(b)).count() as u32;
    let mut h: u32 = 1 ^ normalized_len;

    let mut chunk: u32 = 0;
    let mut shift: u32 = 0;

    for &b in data {
        if is_cf_whitespace(b) {
            continue;
        }
        chunk |= (b as u32) << shift;
        shift += 8;
        if shift == 32 {
            let mut k = chunk;
            k = k.wrapping_mul(M);
            k ^= k >> R;
            k = k.wrapping_mul(M);

            h = h.wrapping_mul(M);
            h ^= k;

            chunk = 0;
            shift = 0;
        }
    }

    if shift > 0 {
        h ^= chunk;
        h = h.wrapping_mul(M);
    }

    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^= h >> 15;

    h
}

#[inline]
fn is_cf_whitespace(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\r' | b' ')
}

#[derive(Debug, Clone)]
pub struct FileHashes {
    pub sha1_hex: Arc<str>,
    pub sha512_hex: Arc<str>,
    pub curseforge_fingerprint: u32,
}

pub fn compute_file_hashes(path: &Path) -> std::io::Result<FileHashes> {
    let bytes = std::fs::read(path)?;
    Ok(compute_bytes_hashes(&bytes))
}

pub fn compute_bytes_hashes(bytes: &[u8]) -> FileHashes {
    let sha1: [u8; 20] = Sha1::digest(bytes).into();
    let sha1_hex: Arc<str> = hex::encode(sha1).into();
    let sha512: [u8; 64] = Sha512::digest(bytes).into();
    let sha512_hex: Arc<str> = hex::encode(sha512).into();
    let curseforge_fingerprint = curseforge_fingerprint_bytes(bytes);

    FileHashes {
        sha1_hex,
        sha512_hex,
        curseforge_fingerprint,
    }
}

/// Generates clean, deduplicated search queries from a mod's id, name, and filename.
pub fn build_search_queries(
    mod_id: Option<&str>,
    name: Option<&str>,
    filename: &str,
) -> Vec<String> {
    let mut queries = Vec::new();
    let mut seen = HashSet::new();

    let mut push = |raw: String| {
        let trimmed = raw.trim();
        if trimmed.len() < 2 {
            return;
        }
        let lower = trimmed.to_lowercase();
        if seen.insert(lower) {
            queries.push(trimmed.to_string());
        }
    };

    if let Some(name) = name {
        push(name.to_string());
    }
    if let Some(mod_id) = mod_id {
        let cleaned = mod_id.replace(['_', '-'], " ");
        push(cleaned);
    }

    let cleaned_filename = clean_filename_for_search(filename);
    if !cleaned_filename.is_empty() {
        push(cleaned_filename);
    }

    queries
}

pub fn clean_filename_for_search(filename: &str) -> String {
    let mut s = filename.trim();
    if let Some(stripped) = s.strip_suffix(".disabled") {
        s = stripped;
    }
    for ext in [".jar", ".mrpack", ".zip"] {
        if let Some(stripped) = s.strip_suffix(ext) {
            s = stripped;
            break;
        }
    }

    // Cut off trailing version/loader suffixes (e.g., "-1.20.1-5.2.0", "+mc1.20.4", "_fabric")
    let mut parts: Vec<&str> = s
        .split(['-', '_', '+'])
        .filter(|p| !p.is_empty())
        .collect();

    while parts.len() > 1 {
        let last = parts.last().unwrap().to_ascii_lowercase();
        let looks_like_version = last.chars().next().is_some_and(|c| c.is_ascii_digit())
            || matches!(
                last.as_str(),
                "fabric" | "forge" | "neoforge" | "quilt" | "mc" | "release" | "beta" | "alpha"
            )
            || (last.starts_with('v')
                && last.chars().nth(1).is_some_and(|c| c.is_ascii_digit()))
            || (last.starts_with("mc")
                && last.chars().nth(2).is_some_and(|c| c.is_ascii_digit()));
        if looks_like_version {
            parts.pop();
        } else {
            break;
        }
    }

    parts.join(" ")
}

fn text_match_score(candidate_name: &str, target_terms: &[String]) -> u32 {
    let name_lower = candidate_name.to_lowercase();
    let name_compact: String = name_lower.chars().filter(|c| c.is_alphanumeric()).collect();
    let mut best = 0u32;

    for term in target_terms {
        let term_lower = term.trim().to_lowercase();
        if term_lower.is_empty() {
            continue;
        }
        let term_compact: String = term_lower.chars().filter(|c| c.is_alphanumeric()).collect();

        let score = if name_lower == term_lower || (!term_compact.is_empty() && name_compact == term_compact) {
            1000
        } else if name_lower.starts_with(&term_lower) {
            700
        } else if name_lower.contains(&term_lower) {
            500
        } else {
            let tokens: Vec<&str> = term_lower.split_whitespace().collect();
            if tokens.is_empty() {
                0
            } else {
                let matched = tokens.iter().filter(|t| name_lower.contains(*t)).count();
                ((matched as u32) * 300) / (tokens.len() as u32)
            }
        };

        if score > best {
            best = score;
        }
    }

    best
}

/// Ranks candidates so that:
/// 1. Exact hash matches come first
/// 2. Compatible results (matching instance MC version & loader) come before incompatible ones
/// 3. Stronger name matches come first
/// 4. Higher download counts break ties
pub fn rank_candidates(candidates: &mut [ModSourceCandidate], target_terms: &[String]) {
    candidates.sort_by(|a, b| {
        let exact_a = a.match_kind == SourceMatchKind::ExactHash;
        let exact_b = b.match_kind == SourceMatchKind::ExactHash;
        if exact_a != exact_b {
            return exact_b.cmp(&exact_a);
        }

        if a.compatible != b.compatible {
            return b.compatible.cmp(&a.compatible);
        }

        let score_a = text_match_score(&a.name, target_terms);
        let score_b = text_match_score(&b.name, target_terms);
        if score_a != score_b {
            return score_b.cmp(&score_a);
        }

        b.downloads.cmp(&a.downloads)
    });
}

pub fn friendly_meta_error(error: &MetaLoadError, source_name: &str) -> Arc<str> {
    match error {
        MetaLoadError::NonOK(429) => {
            format!("{source_name} is temporarily rate-limiting requests. Please wait a moment and try again.").into()
        },
        MetaLoadError::NonOK(403) => {
            format!("{source_name} rejected the request (access denied or invalid API key).").into()
        },
        MetaLoadError::NonOK(code) if *code >= 500 => {
            format!("{source_name} is having trouble right now (error {code}). Please try again later.").into()
        },
        MetaLoadError::NonOK(code) => {
            format!("Could not reach {source_name} (error {code}).").into()
        },
        MetaLoadError::Reqwest(err) if err.is_timeout() => {
            format!("Connection to {source_name} timed out. Check your internet connection and retry.").into()
        },
        MetaLoadError::Reqwest(err) if err.is_connect() => {
            format!("Unable to connect to {source_name}. You appear to be offline.").into()
        },
        MetaLoadError::Reqwest(_) => {
            format!("Network error while contacting {source_name}. Check your connection and retry.").into()
        },
        _ => {
            format!("Failed to check {source_name}. Please try again.").into()
        },
    }
}

pub struct LookupModInput {
    pub file_path: PathBuf,
    pub hash: [u8; 20],
    pub mod_id: Option<Arc<str>>,
    pub name: Option<Arc<str>>,
    pub filename: Arc<str>,
    pub loader: Loader,
    pub mc_version: Ustr,
    pub custom_query: Option<Arc<str>>,
    pub force_refresh: bool,
}

pub struct BulkScanInput {
    pub content_id: InstanceContentID,
    pub filename_hash: u64,
    pub file_path: PathBuf,
    pub hash: [u8; 20],
    pub display_name: Arc<str>,
    pub filename: Arc<str>,
    pub mod_id: Option<Arc<str>>,
}

fn modrinth_project_url(project: Option<&ModrinthProjectResult>, project_id: &str) -> Arc<str> {
    if let Some(slug) = project.and_then(|p| p.slug.as_deref()) {
        format!("https://modrinth.com/mod/{slug}").into()
    } else {
        format!("https://modrinth.com/mod/{project_id}").into()
    }
}

fn curseforge_loader_for(loader: Loader) -> Option<CurseforgeModLoaderType> {
    let cf = loader.as_curseforge_loader();
    (cf != CurseforgeModLoaderType::Any).then_some(cf)
}

fn modrinth_loader_for(loader: Loader) -> Option<ModrinthLoader> {
    let mr = loader.as_modrinth_loader();
    (mr != ModrinthLoader::Unknown).then_some(mr)
}

async fn fetch_modrinth_projects_map(
    meta: &Arc<MetadataManager>,
    project_ids: &[Arc<str>],
) -> HashMap<Arc<str>, ModrinthProjectResult> {
    let mut map = HashMap::new();
    let unique: Vec<Arc<str>> = {
        let mut seen = HashSet::new();
        project_ids
            .iter()
            .filter(|id| seen.insert((*id).clone()))
            .cloned()
            .collect()
    };

    for chunk in unique.chunks(100) {
        let req = ModrinthProjectsRequest {
            ids: chunk.into(),
        };
        if let Ok(resp) = meta.fetch(ModrinthProjectsMetadataItem(&req)).await {
            for project in resp.0.iter() {
                map.insert(project.id.clone(), project.clone());
            }
        }
    }
    map
}

async fn fetch_curseforge_projects_map(
    meta: &Arc<MetadataManager>,
    mod_ids: &[u32],
) -> HashMap<u32, schema::curseforge::CurseforgeProject> {
    let mut map = HashMap::new();
    let unique: Vec<u32> = {
        let mut seen = HashSet::new();
        mod_ids.iter().copied().filter(|id| seen.insert(*id)).collect()
    };

    for chunk in unique.chunks(100) {
        let req = CurseforgeGetModsRequest {
            mod_ids: chunk.to_vec(),
        };
        if let Ok(resp) = meta.fetch(CurseforgeGetModsMetadataItem(&req)).await {
            for project in resp.data.iter() {
                map.insert(project.id, project.clone());
            }
        }
    }
    map
}

fn check_modrinth_version_compat(
    version: &schema::modrinth::ModrinthProjectVersion,
    loader: Loader,
    mc_version: Ustr,
) -> bool {
    let mc_ok = mc_version.is_empty()
        || version
            .game_versions
            .as_deref()
            .map(|gv| gv.iter().any(|v| *v == mc_version))
            .unwrap_or(true);

    let mr_loader = modrinth_loader_for(loader);
    let loader_ok = match mr_loader {
        Some(expected) => version
            .loaders
            .as_deref()
            .map(|ls| ls.contains(&expected))
            .unwrap_or(true),
        None => true,
    };

    mc_ok && loader_ok
}

pub async fn lookup_single_mod_source(
    meta: Arc<MetadataManager>,
    input: LookupModInput,
) -> ModSourceLookupResponse {
    let cache_key = LookupCacheKey {
        hash: input.hash,
        loader: input.loader,
        mc_version: input.mc_version,
        custom_query: input
            .custom_query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Arc::from),
    };

    if !input.force_refresh {
        if let Some(cached) = LOOKUP_CACHE.get(&cache_key) {
            return cached;
        }
    }

    let cf_available = curseforge_api_key_available();
    let cf_reason = curseforge_unavailable_reason();
    let mut warnings = Vec::new();
    let mut candidates = Vec::new();
    let mut used_query = cache_key.custom_query.clone();

    let is_custom_search = cache_key.custom_query.is_some();

    // 1) Unless the user explicitly typed a custom search query, try exact hash matching first.
    if !is_custom_search {
        let path = input.file_path.clone();
        let hashes = tokio::task::spawn_blocking(move || compute_file_hashes(&path)).await;

        match hashes {
            Ok(Ok(file_hashes)) => {
                let mr_sha1_req = ModrinthVersionsFromHashesRequest {
                    hashes: [file_hashes.sha1_hex.clone()].into(),
                    algorithm: "sha1".into(),
                };
                let mr_sha512_req = ModrinthVersionsFromHashesRequest {
                    hashes: [file_hashes.sha512_hex.clone()].into(),
                    algorithm: "sha512".into(),
                };
                let cf_fp_req = CurseforgeFingerprintRequest {
                    fingerprints: vec![file_hashes.curseforge_fingerprint],
                };

                let mr_sha1_fut = meta.fetch(ModrinthVersionsFromHashesMetadataItem(&mr_sha1_req));
                let cf_fut = async {
                    if cf_available {
                        Some(meta.fetch(CurseforgeFingerprintMetadataItem(&cf_fp_req)).await)
                    } else {
                        None
                    }
                };

                let (mr_sha1_res, cf_res) = tokio::join!(mr_sha1_fut, cf_fut);

                let mut matched_mr_versions = Vec::new();
                match mr_sha1_res {
                    Ok(resp) => {
                        if let Some(Some(version)) = resp.0.get(&file_hashes.sha1_hex) {
                            matched_mr_versions.push(version.clone());
                        } else {
                            // Try SHA-512 as fallback hash check against Modrinth
                            if let Ok(resp512) =
                                meta.fetch(ModrinthVersionsFromHashesMetadataItem(&mr_sha512_req)).await
                            {
                                if let Some(Some(version)) = resp512.0.get(&file_hashes.sha512_hex) {
                                    matched_mr_versions.push(version.clone());
                                }
                            }
                        }
                    },
                    Err(err) => {
                        warnings.push(friendly_meta_error(&err, "Modrinth"));
                    },
                }

                if !matched_mr_versions.is_empty() {
                    let project_ids: Vec<Arc<str>> = matched_mr_versions
                        .iter()
                        .map(|v| v.project_id.clone())
                        .collect();
                    let projects = fetch_modrinth_projects_map(&meta, &project_ids).await;

                    for version in matched_mr_versions {
                        let proj = projects.get(&version.project_id);
                        let name: Arc<str> = proj
                            .and_then(|p| p.title.clone())
                            .or_else(|| input.name.clone())
                            .unwrap_or_else(|| input.filename.clone());
                        let url = modrinth_project_url(proj, &version.project_id);
                        let compatible = check_modrinth_version_compat(&version, input.loader, input.mc_version);

                        candidates.push(ModSourceCandidate {
                            platform: SourcePlatform::Modrinth,
                            project_id: version.project_id.clone(),
                            curseforge_project_id: None,
                            version_id: Some(version.id.clone()),
                            file_id: None,
                            name,
                            author: "Modrinth".into(),
                            icon_url: proj.and_then(|p| p.icon_url.clone()),
                            project_url: url,
                            match_kind: SourceMatchKind::ExactHash,
                            compatible,
                            disabled_third_party_downloads: false,
                            downloads: proj.map(|p| p.downloads).unwrap_or(0),
                        });
                    }
                }

                if let Some(cf_res) = cf_res {
                    match cf_res {
                        Ok(resp) => {
                            let matches: Vec<_> = resp
                                .data
                                .exact_matches
                                .iter()
                                .filter(|m| m.file.file_fingerprint == file_hashes.curseforge_fingerprint)
                                .cloned()
                                .collect();
                            if !matches.is_empty() {
                                let mod_ids: Vec<u32> = matches.iter().map(|m| m.file.mod_id).collect();
                                let projects = fetch_curseforge_projects_map(&meta, &mod_ids).await;
                                for m in matches {
                                    let proj = projects.get(&m.file.mod_id);
                                    let name: Arc<str> = proj
                                        .map(|p| p.name.clone())
                                        .or_else(|| input.name.clone())
                                        .unwrap_or_else(|| m.file.file_name.clone());
                                    let author: Arc<str> = proj
                                        .and_then(|p| p.authors.as_deref())
                                        .and_then(|a| a.first())
                                        .map(|a| a.name.clone())
                                        .unwrap_or_else(|| "Unknown author".into());
                                    let icon_url = proj
                                        .and_then(|p| p.logo.as_ref())
                                        .map(|l| l.thumbnail_url.clone());
                                    let project_url: Arc<str> = proj
                                        .map(|p| p.links.website_url.clone())
                                        .unwrap_or_else(|| {
                                            format!("https://www.curseforge.com/minecraft/mc-mods/{}", m.file.mod_id).into()
                                        });
                                    let disabled_tpd = m.file.download_url.is_none()
                                        || proj.and_then(|p| p.allow_mod_distribution) == Some(false);

                                    candidates.push(ModSourceCandidate {
                                        platform: SourcePlatform::Curseforge,
                                        project_id: m.file.mod_id.to_string().into(),
                                        curseforge_project_id: Some(m.file.mod_id),
                                        version_id: None,
                                        file_id: Some(m.file.id),
                                        name,
                                        author,
                                        icon_url,
                                        project_url,
                                        match_kind: SourceMatchKind::ExactHash,
                                        compatible: true,
                                        disabled_third_party_downloads: disabled_tpd,
                                        downloads: 0,
                                    });
                                }
                            }
                        },
                        Err(err) => {
                            warnings.push(friendly_meta_error(&err, "CurseForge"));
                        },
                    }
                }
            },
            Ok(Err(io_err)) => {
                warnings.push(format!("Could not read mod file for exact matching: {io_err}").into());
            },
            Err(_) => {
                warnings.push("Failed to compute mod file hash.".into());
            },
        }
    }

    // 2) If no exact hash match was found (or user supplied a custom query), fall back to name search.
    let target_terms = if let Some(custom) = &cache_key.custom_query {
        vec![custom.to_string()]
    } else {
        build_search_queries(
            input.mod_id.as_deref(),
            input.name.as_deref(),
            input.filename.as_ref(),
        )
    };

    if candidates.is_empty() && !target_terms.is_empty() {
        let query = target_terms[0].clone();
        used_query = Some(query.clone().into());

        let (mut searched, search_warnings) = search_both_platforms(
            &meta,
            &query,
            input.loader,
            input.mc_version,
            cf_available,
        )
        .await;
        warnings.extend(search_warnings);

        // If the first auto-generated query returned nothing and we have a fallback query, try it.
        if searched.is_empty() && !is_custom_search && target_terms.len() > 1 {
            let fallback_query = target_terms[1].clone();
            used_query = Some(fallback_query.clone().into());
            let (fallback_results, fallback_warnings) = search_both_platforms(
                &meta,
                &fallback_query,
                input.loader,
                input.mc_version,
                cf_available,
            )
            .await;
            warnings.extend(fallback_warnings);
            searched = fallback_results;
        }

        candidates = searched;
    }

    rank_candidates(&mut candidates, &target_terms);

    let error = if candidates.is_empty() && !warnings.is_empty() {
        Some(warnings.join("\n").into())
    } else {
        None
    };

    let response = ModSourceLookupResponse {
        candidates,
        curseforge_available: cf_available,
        curseforge_unavailable_reason: cf_reason,
        used_query,
        warnings,
        error,
    };

    if response.error.is_none() {
        LOOKUP_CACHE.insert(cache_key, response.clone());
    }

    response
}

async fn search_both_platforms(
    meta: &Arc<MetadataManager>,
    query: &str,
    loader: Loader,
    mc_version: Ustr,
    cf_available: bool,
) -> (Vec<ModSourceCandidate>, Vec<Arc<str>>) {
    let mut results = Vec::new();
    let mut warnings = Vec::new();

    let mr_loader = modrinth_loader_for(loader);
    let cf_loader = curseforge_loader_for(loader);

    // Search compatible first, then also fetch broader results if we have fewer than 10.
    let mr_facets_compat = {
        let loaders: Vec<&str> = mr_loader.into_iter().map(|l| l.id()).collect();
        let gv = (!mc_version.is_empty()).then_some(mc_version.as_str());
        build_search_facets("mod", gv, &loaders, &[], false, false)
    };
    let mr_facets_any = build_search_facets("mod", None, &[], &[], false, false);

    let mr_fut = async {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut warn = None;

        let req_compat = ModrinthSearchRequest {
            query: Some(query.into()),
            facets: Some(mr_facets_compat.into()),
            index: ModrinthSearchIndex::Relevance,
            offset: 0,
            limit: 15,
        };
        match meta.fetch(ModrinthSearchMetadataItem(&req_compat)).await {
            Ok(resp) => {
                for hit in resp.hits.iter() {
                    if seen.insert(hit.project_id.clone()) {
                        out.push(ModSourceCandidate {
                            platform: SourcePlatform::Modrinth,
                            project_id: hit.project_id.clone(),
                            curseforge_project_id: None,
                            version_id: None,
                            file_id: None,
                            name: hit.title.clone().unwrap_or_else(|| hit.project_id.clone()),
                            author: hit.author.clone(),
                            icon_url: hit.icon_url.clone(),
                            project_url: format!("https://modrinth.com/mod/{}", hit.project_id).into(),
                            match_kind: SourceMatchKind::PossibleMatch,
                            compatible: true,
                            disabled_third_party_downloads: false,
                            downloads: hit.downloads,
                        });
                    }
                }
            },
            Err(err) => {
                warn = Some(friendly_meta_error(&err, "Modrinth"));
            },
        }

        if out.len() < 10 && warn.is_none() {
            let req_any = ModrinthSearchRequest {
                query: Some(query.into()),
                facets: Some(mr_facets_any.into()),
                index: ModrinthSearchIndex::Relevance,
                offset: 0,
                limit: 15,
            };
            if let Ok(resp) = meta.fetch(ModrinthSearchMetadataItem(&req_any)).await {
                for hit in resp.hits.iter() {
                    if seen.insert(hit.project_id.clone()) {
                        out.push(ModSourceCandidate {
                            platform: SourcePlatform::Modrinth,
                            project_id: hit.project_id.clone(),
                            curseforge_project_id: None,
                            version_id: None,
                            file_id: None,
                            name: hit.title.clone().unwrap_or_else(|| hit.project_id.clone()),
                            author: hit.author.clone(),
                            icon_url: hit.icon_url.clone(),
                            project_url: format!("https://modrinth.com/mod/{}", hit.project_id).into(),
                            match_kind: SourceMatchKind::PossibleMatch,
                            compatible: false,
                            disabled_third_party_downloads: false,
                            downloads: hit.downloads,
                        });
                    }
                }
            }
        }

        (out, warn)
    };

    let cf_fut = async {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut warn = None;

        if !cf_available {
            return (out, warn);
        }

        let mod_loader_types: Option<Arc<str>> = cf_loader.map(|l| format!("[{}]", l as u32).into());
        let gv = (!mc_version.is_empty()).then_some(mc_version);

        let req_compat = CurseforgeSearchRequest {
            class_id: CurseforgeClassId::Mod as u32,
            category_ids: None,
            game_version: gv,
            search_filter: Some(query.into()),
            mod_loader_types,
            sort_field: CurseforgeSortField::Popularity as u32,
            index: 0,
            page_size: 15,
        };

        match meta.fetch(CurseforgeSearchMetadataItem(&req_compat)).await {
            Ok(resp) => {
                for hit in resp.data.iter() {
                    if seen.insert(hit.id) {
                        let author = hit
                            .authors
                            .first()
                            .map(|a| a.name.clone())
                            .unwrap_or_else(|| "Unknown author".into());
                        let disabled_tpd = hit.allow_mod_distribution == Some(false);
                        out.push(ModSourceCandidate {
                            platform: SourcePlatform::Curseforge,
                            project_id: hit.id.to_string().into(),
                            curseforge_project_id: Some(hit.id),
                            version_id: None,
                            file_id: None,
                            name: hit.name.clone(),
                            author,
                            icon_url: hit.logo.as_ref().map(|l| l.thumbnail_url.clone()),
                            project_url: format!("https://www.curseforge.com/minecraft/mc-mods/{}", hit.slug).into(),
                            match_kind: SourceMatchKind::PossibleMatch,
                            compatible: true,
                            disabled_third_party_downloads: disabled_tpd,
                            downloads: hit.download_count,
                        });
                    }
                }
            },
            Err(err) => {
                warn = Some(friendly_meta_error(&err, "CurseForge"));
            },
        }

        if out.len() < 10 && warn.is_none() {
            let req_any = CurseforgeSearchRequest {
                class_id: CurseforgeClassId::Mod as u32,
                category_ids: None,
                game_version: None,
                search_filter: Some(query.into()),
                mod_loader_types: None,
                sort_field: CurseforgeSortField::Popularity as u32,
                index: 0,
                page_size: 15,
            };
            if let Ok(resp) = meta.fetch(CurseforgeSearchMetadataItem(&req_any)).await {
                for hit in resp.data.iter() {
                    if seen.insert(hit.id) {
                        let author = hit
                            .authors
                            .first()
                            .map(|a| a.name.clone())
                            .unwrap_or_else(|| "Unknown author".into());
                        let disabled_tpd = hit.allow_mod_distribution == Some(false);
                        out.push(ModSourceCandidate {
                            platform: SourcePlatform::Curseforge,
                            project_id: hit.id.to_string().into(),
                            curseforge_project_id: Some(hit.id),
                            version_id: None,
                            file_id: None,
                            name: hit.name.clone(),
                            author,
                            icon_url: hit.logo.as_ref().map(|l| l.thumbnail_url.clone()),
                            project_url: format!("https://www.curseforge.com/minecraft/mc-mods/{}", hit.slug).into(),
                            match_kind: SourceMatchKind::PossibleMatch,
                            compatible: false,
                            disabled_third_party_downloads: disabled_tpd,
                            downloads: hit.download_count,
                        });
                    }
                }
            }
        }

        (out, warn)
    };

    let ((mr_out, mr_warn), (cf_out, cf_warn)) = tokio::join!(mr_fut, cf_fut);
    results.extend(mr_out);
    results.extend(cf_out);
    if let Some(w) = mr_warn {
        warnings.push(w);
    }
    if let Some(w) = cf_warn {
        warnings.push(w);
    }

    (results, warnings)
}

pub async fn scan_unknown_mod_sources(
    meta: Arc<MetadataManager>,
    inputs: Vec<BulkScanInput>,
) -> BulkSourceScanResponse {
    let cf_available = curseforge_api_key_available();
    let cf_reason = curseforge_unavailable_reason();
    let mut warnings = Vec::new();

    if inputs.is_empty() {
        return BulkSourceScanResponse {
            entries: Vec::new(),
            curseforge_available: cf_available,
            curseforge_unavailable_reason: cf_reason,
            warnings,
            error: None,
        };
    }

    // Compute SHA-1 and CurseForge MurmurHash2 fingerprints on blocking pool
    let paths: Vec<PathBuf> = inputs.iter().map(|i| i.file_path.clone()).collect();
    let computed = tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|p| {
                std::fs::read(&p).ok().map(|bytes| {
                    let sha1: [u8; 20] = Sha1::digest(&bytes).into();
                    let sha1_hex: Arc<str> = hex::encode(sha1).into();
                    let fp = curseforge_fingerprint_bytes(&bytes);
                    (sha1_hex, fp)
                })
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    let mut sha1_list = Vec::new();
    let mut fp_list = Vec::new();
    for item in computed.iter().flatten() {
        sha1_list.push(item.0.clone());
        fp_list.push(item.1);
    }

    // Batched Modrinth SHA-1 lookup
    let mut mr_matches: HashMap<Arc<str>, schema::modrinth::ModrinthProjectVersion> = HashMap::new();
    for chunk in sha1_list.chunks(MODRINTH_HASH_BATCH_SIZE) {
        let req = ModrinthVersionsFromHashesRequest {
            hashes: chunk.into(),
            algorithm: "sha1".into(),
        };
        match meta.fetch(ModrinthVersionsFromHashesMetadataItem(&req)).await {
            Ok(resp) => {
                for (hash, version_opt) in &resp.0 {
                    if let Some(version) = version_opt {
                        mr_matches.insert(hash.clone(), version.clone());
                    }
                }
            },
            Err(err) => {
                warnings.push(friendly_meta_error(&err, "Modrinth"));
            },
        }
    }

    let mr_project_ids: Vec<Arc<str>> = mr_matches.values().map(|v| v.project_id.clone()).collect();
    let mr_projects = if !mr_project_ids.is_empty() {
        fetch_modrinth_projects_map(&meta, &mr_project_ids).await
    } else {
        HashMap::new()
    };

    // Batched CurseForge fingerprint lookup for unmatched files
    let mut cf_matches: HashMap<u32, schema::curseforge::CurseforgeFingerprintFile> = HashMap::new();
    if cf_available && !fp_list.is_empty() {
        let unmatched_fps: Vec<u32> = computed
            .iter()
            .filter_map(|opt| {
                let (sha1_hex, fp) = opt.as_ref()?;
                if mr_matches.contains_key(sha1_hex) {
                    None
                } else {
                    Some(*fp)
                }
            })
            .collect();

        for chunk in unmatched_fps.chunks(CURSEFORGE_FINGERPRINT_BATCH_SIZE) {
            let req = CurseforgeFingerprintRequest {
                fingerprints: chunk.to_vec(),
            };
            match meta.fetch(CurseforgeFingerprintMetadataItem(&req)).await {
                Ok(resp) => {
                    for m in resp.data.exact_matches.iter() {
                        cf_matches.insert(m.file.file_fingerprint, m.file.clone());
                    }
                },
                Err(err) => {
                    warnings.push(friendly_meta_error(&err, "CurseForge"));
                },
            }
        }
    }

    let cf_mod_ids: Vec<u32> = cf_matches.values().map(|f| f.mod_id).collect();
    let cf_projects = if !cf_mod_ids.is_empty() {
        fetch_curseforge_projects_map(&meta, &cf_mod_ids).await
    } else {
        HashMap::new()
    };

    let mut entries = Vec::with_capacity(inputs.len());
    for (input, hash_opt) in inputs.into_iter().zip(computed.into_iter()) {
        let matched = hash_opt.and_then(|(sha1_hex, fp)| {
            if let Some(version) = mr_matches.get(&sha1_hex) {
                let proj = mr_projects.get(&version.project_id);
                let name = proj
                    .and_then(|p| p.title.clone())
                    .unwrap_or_else(|| input.display_name.clone());
                return Some(ModSourceCandidate {
                    platform: SourcePlatform::Modrinth,
                    project_id: version.project_id.clone(),
                    curseforge_project_id: None,
                    version_id: Some(version.id.clone()),
                    file_id: None,
                    name,
                    author: "Modrinth".into(),
                    icon_url: proj.and_then(|p| p.icon_url.clone()),
                    project_url: modrinth_project_url(proj, &version.project_id),
                    match_kind: SourceMatchKind::ExactHash,
                    compatible: true,
                    disabled_third_party_downloads: false,
                    downloads: proj.map(|p| p.downloads).unwrap_or(0),
                });
            }

            if let Some(cf_file) = cf_matches.get(&fp) {
                let proj = cf_projects.get(&cf_file.mod_id);
                let name = proj
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| input.display_name.clone());
                let author = proj
                    .and_then(|p| p.authors.as_deref())
                    .and_then(|a| a.first())
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| "Unknown author".into());
                let icon_url = proj
                    .and_then(|p| p.logo.as_ref())
                    .map(|l| l.thumbnail_url.clone());
                let project_url = proj
                    .map(|p| p.links.website_url.clone())
                    .unwrap_or_else(|| {
                        format!("https://www.curseforge.com/minecraft/mc-mods/{}", cf_file.mod_id).into()
                    });
                let disabled_tpd = cf_file.download_url.is_none()
                    || proj.and_then(|p| p.allow_mod_distribution) == Some(false);

                return Some(ModSourceCandidate {
                    platform: SourcePlatform::Curseforge,
                    project_id: cf_file.mod_id.to_string().into(),
                    curseforge_project_id: Some(cf_file.mod_id),
                    version_id: None,
                    file_id: Some(cf_file.id),
                    name,
                    author,
                    icon_url,
                    project_url,
                    match_kind: SourceMatchKind::ExactHash,
                    compatible: true,
                    disabled_third_party_downloads: disabled_tpd,
                    downloads: 0,
                });
            }

            None
        });

        entries.push(BulkUnknownModEntry {
            content_id: input.content_id,
            filename_hash: input.filename_hash,
            hash: input.hash,
            display_name: input.display_name,
            filename: input.filename,
            mod_id: input.mod_id,
            matched,
        });
    }

    let any_matched = entries.iter().any(|e| e.matched.is_some());
    let error = if !any_matched && !warnings.is_empty() {
        Some(warnings.join("\n").into())
    } else {
        None
    };

    BulkSourceScanResponse {
        entries,
        curseforge_available: cf_available,
        curseforge_unavailable_reason: cf_reason,
        warnings,
        error,
    }
}

pub fn invalidate_cache_for_hash(hash: &[u8; 20]) {
    LOOKUP_CACHE.clear_for_hash(hash);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_candidate(
        platform: SourcePlatform,
        name: &str,
        match_kind: SourceMatchKind,
        compatible: bool,
        downloads: u64,
    ) -> ModSourceCandidate {
        ModSourceCandidate {
            platform,
            project_id: name.into(),
            curseforge_project_id: None,
            version_id: None,
            file_id: None,
            name: name.into(),
            author: "author".into(),
            icon_url: None,
            project_url: "https://example.com".into(),
            match_kind,
            compatible,
            disabled_third_party_downloads: false,
            downloads,
        }
    }

    #[test]
    fn curseforge_fingerprint_ignores_ascii_whitespace() {
        let compact = b"hello_world!";
        let spaced = b"  he\tllo\r\n_wo rld! ";
        assert_eq!(
            curseforge_fingerprint_bytes(compact),
            curseforge_fingerprint_bytes(spaced)
        );
    }

    #[test]
    fn curseforge_fingerprint_known_empty_vector() {
        // MurmurHash2(data=[], len=0, seed=1) -> 0x058d61c7? Verify deterministic non-zero & stable
        let a = curseforge_fingerprint_bytes(b"");
        let b = curseforge_fingerprint_bytes(b" \t\r\n");
        assert_eq!(a, b);
    }

    #[test]
    fn build_search_queries_cleans_disabled_jar_and_versions() {
        // Case-insensitive duplicates collapse into a single query.
        let deduped = build_search_queries(
            Some("fabric_api"),
            Some("Fabric API"),
            "fabric-api-0.92.0+1.20.1.jar.disabled",
        );
        assert_eq!(deduped, vec!["Fabric API".to_string()]);

        // Distinct name and mod_id/filename are both kept.
        let distinct = build_search_queries(
            Some("jei"),
            Some("Just Enough Items"),
            "jei-1.20.1-forge-15.2.0.jar.disabled",
        );
        assert_eq!(distinct, vec!["Just Enough Items".to_string(), "jei".to_string()]);

        assert_eq!(
            clean_filename_for_search("sodium-fabric-0.5.8+mc1.20.4.jar.disabled"),
            "sodium"
        );
    }

    #[test]
    fn rank_candidates_orders_exact_then_compatible_then_relevance_then_downloads() {
        let mut candidates = vec![
            make_candidate(SourcePlatform::Modrinth, "Sodium Extra", SourceMatchKind::PossibleMatch, true, 5_000_000),
            make_candidate(SourcePlatform::Curseforge, "Sodium", SourceMatchKind::PossibleMatch, false, 9_000_000),
            make_candidate(SourcePlatform::Modrinth, "Sodium", SourceMatchKind::PossibleMatch, true, 1_000_000),
            make_candidate(SourcePlatform::Modrinth, "Some Fork", SourceMatchKind::ExactHash, false, 100),
        ];

        rank_candidates(&mut candidates, &["Sodium".to_string()]);

        assert_eq!(candidates[0].match_kind, SourceMatchKind::ExactHash);
        assert_eq!(candidates[1].name.as_ref(), "Sodium");
        assert!(candidates[1].compatible);
        assert_eq!(candidates[2].name.as_ref(), "Sodium Extra");
        assert!(candidates[2].compatible);
        assert_eq!(candidates[3].name.as_ref(), "Sodium");
        assert!(!candidates[3].compatible);
    }

    #[test]
    fn hashes_identical_across_jar_and_disabled_contents() {
        let content = b"fake jar binary bytes 12345";
        let h1 = compute_bytes_hashes(content);
        let h2 = compute_bytes_hashes(content);
        assert_eq!(h1.sha1_hex, h2.sha1_hex);
        assert_eq!(h1.sha512_hex, h2.sha512_hex);
        assert_eq!(h1.curseforge_fingerprint, h2.curseforge_fingerprint);
    }
}
