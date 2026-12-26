use std::{
    collections::HashSet, hash::{DefaultHasher, Hash, Hasher}, path::{Path, PathBuf}, sync::Arc, time::{Instant, SystemTime, UNIX_EPOCH}
};

use base64::Engine;
use bridge::{
    instance::{
        ContentFolder, ContentSummary, ContentUpdateContext, ContentUpdateStatus, InstanceContentID, InstanceContentSummary, InstanceID, InstancePath, InstancePlaytime, InstanceServerSummary, InstanceStatus, InstanceWorldSummary
    }, keep_alive::KeepAliveHandle, message::{BridgeDataLoadState, MessageToFrontend}, notify_signal::{KeepAliveNotifySignal, KeepAliveNotifySignalHandle}, safe_path::SafePath,
};
use command::PandoraProcess;
use enum_map::EnumMap;
use futures::FutureExt;
use rayon::prelude::*;
use rustc_hash::FxHashSet;
use schema::{auxiliary::{AuxDisabledChildren, AuxiliaryContentMeta}, content::InstanceModSources, instance::InstanceConfiguration, loader::Loader, mod_profiles::ModProfiles, unique_bytes::UniqueBytes};
use serde::{Deserialize, Serialize};
use strum::IntoEnumIterator;
use thiserror::Error;

use ustr::Ustr;

use crate::{BackendState, BackendStateFileWatching, WatchTarget, fs::{FolderChanges, IoOrSerializationError}, id_slab::{GetId, Id}, launcher_import, mod_metadata::{ContentUpdateAction, ContentUpdateKey, ModMetadataManager}, persistent::Persistent, server_list_pinger::{PingResult, ServerListPinger}};

#[derive(Debug)]
pub struct Instance {
    pub id: InstanceID,
    pub root_path: Arc<Path>,
    pub dot_minecraft_path: Arc<Path>,
    pub server_dat_path: Arc<Path>,
    pub saves_path: Arc<Path>,
    pub name: Ustr,
    pub icon: Option<UniqueBytes>,
    pub configuration: Persistent<InstanceConfiguration>,
    pub stats: Persistent<InstanceStats>,
    pub mod_profiles: Persistent<ModProfiles>,
    pub mod_sources: Persistent<InstanceModSources>,
    pub mod_profile_lock: Arc<tokio::sync::Mutex<()>>,

    pub launch_keepalive: Option<KeepAliveHandle>,
    pub processes: Vec<PandoraProcess>,
    pub closing_processes: Vec<(PandoraProcess, Instant)>,
    session_started_at: Option<Instant>,
    pub discord_session_start_unix_secs: Option<u64>,
    pub discord_rpc_suppressed: bool,

    pub worlds_state: BridgeDataLoadState,
    dirty_worlds: FolderChanges,
    pending_worlds_load: Option<KeepAliveNotifySignalHandle>,
    worlds: Option<Arc<[InstanceWorldSummary]>>,

    pub servers_state: BridgeDataLoadState,
    dirty_servers: bool,
    pending_servers_load: Option<KeepAliveNotifySignalHandle>,
    servers: Option<Arc<[InstanceServerSummary]>>,

    content_generation: usize,

    pub frozen_mods_folder: bool,
    pub content_state: enum_map::EnumMap<ContentFolder, ContentFolderState>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstanceStats {
    pub total_playtime_secs: u64,
    pub session_count: u64,
    #[serde(default)]
    pub last_played_unix_ms: Option<i64>,
}

#[derive(Debug)]
pub struct ContentFolderState {
    pub path: Arc<Path>,
    pub load_state: BridgeDataLoadState,
    dirty_paths: FolderChanges,
    generation: usize,
    pending_load: Option<KeepAliveNotifySignalHandle>,
    summaries: Option<Arc<[InstanceContentSummary]>>,
}

impl ContentFolderState {
    pub fn new(path: Arc<Path>) -> Self {
        Self {
            path,
            load_state: BridgeDataLoadState::default(),
            dirty_paths: FolderChanges::all_dirty(),
            generation: 0,
            pending_load: None,
            summaries: None,
        }
    }

    pub fn summaries(&self) -> Option<&Arc<[InstanceContentSummary]>> {
        self.summaries.as_ref()
    }
}

impl Id for InstanceID {
    fn get_index(&self) -> usize {
        self.index
    }
}

impl GetId for Instance {
    type Id = InstanceID;

    fn get_id(&self) -> Self::Id {
        self.id
    }
}

#[derive(Error, Debug)]
pub enum InstanceLoadError {
    #[error("Not a directory")]
    NotADirectory,
    #[error("An I/O error occured while trying to read the instance")]
    IoError(#[from] std::io::Error),
    #[error("A serialization error occured while trying to read the instance")]
    SerdeError(#[from] serde_json::Error),
}

impl From<IoOrSerializationError> for InstanceLoadError {
    fn from(value: IoOrSerializationError) -> Self {
        match value {
            IoOrSerializationError::Io(error) => Self::IoError(error),
            IoOrSerializationError::Serialization(error) => Self::SerdeError(error),
        }
    }
}

pub struct InstanceContentDirectories {
    pub dot_minecraft: Arc<Path>,
    pub content_folders: EnumMap<ContentFolder, Arc<Path>>,
}

impl InstanceContentDirectories {
    pub fn resolve(&self, instance_path: InstancePath) -> PathBuf {
        match instance_path {
            InstancePath::InDotMinecraft(safe_path) => safe_path.to_path(&self.dot_minecraft),
            InstancePath::InContentFolder { folder, path } => {
                path.to_path(&self.content_folders[folder])
            },
        }
    }
}

impl Instance {
    pub fn should_send_notifications(&self) -> bool {
        return self.name != schema::quickplay::INSTANCE_NAME;
    }

    pub fn on_root_renamed(&mut self, backend: &Arc<BackendState>, path: &Path) {
        log::info!("Instance {:?} has been moved to {:?}", self.root_path, path);

        self.name = path.file_name().unwrap().to_string_lossy().into_owned().into();
        self.root_path = path.into();
        self.configuration = Persistent::load_or(path.join("info_v1.json").into(), self.configuration.get().clone());
        self.stats = Persistent::load_or(path.join("stats_v1.json").into(), self.stats.get().clone());
        self.mod_profiles = Persistent::load_or(path.join("mod_profiles_v1.json").into(), self.mod_profiles.get().clone());
        self.mod_sources = Persistent::load_or(path.join("mod_sources_v1.json").into(), self.mod_sources.get().clone());

        let mut dot_minecraft_path = path.to_owned();
        dot_minecraft_path.push(".minecraft");

        for content_folder in ContentFolder::iter() {
            self.content_state[content_folder].path = dot_minecraft_path.join(content_folder.folder_name()).into();
            self.mark_content_dirty(backend, content_folder, FolderChanges::all_dirty(), true);
        }

        self.server_dat_path = dot_minecraft_path.join("servers.dat").into();
        self.mark_servers_dirty(backend, true);

        self.saves_path = dot_minecraft_path.join("saves").into();
        self.mark_world_dirty(backend, FolderChanges::all_dirty(), true);

        self.dot_minecraft_path = dot_minecraft_path.into();
    }

    pub fn rewatch_directories(&mut self, file_watching: &mut BackendStateFileWatching) {
        let mut watch_dot_minecraft = false;

        if self.servers_state.is_not_unloaded() {
            watch_dot_minecraft = true;
        }

        if self.worlds_state.is_not_unloaded() {
            file_watching.watch_filesystem(self.saves_path.clone(), WatchTarget::InstanceSavesDir { id: self.id });
            watch_dot_minecraft = true;
        }

        for folder in ContentFolder::iter() {
            if self.content_state[folder].load_state.is_not_unloaded() {
                file_watching.watch_filesystem(self.content_state[folder].path.clone(), WatchTarget::InstanceContentDir { id: self.id, folder });
                watch_dot_minecraft = true;
            }
        }

        if watch_dot_minecraft {
            file_watching.watch_filesystem(self.dot_minecraft_path.clone(), WatchTarget::InstanceDotMinecraftDir { id: self.id });
        }
    }

    pub fn mark_all_dirty(&mut self, backend: &Arc<BackendState>, reload: bool) {
        for content_folder in ContentFolder::iter() {
            self.mark_content_dirty(backend, content_folder, FolderChanges::all_dirty(), reload);
        }
        self.mark_servers_dirty(backend, reload);
        self.mark_world_dirty(backend, FolderChanges::all_dirty(), reload);
    }

    // todo: we can remove the second return argument because the content folder is now stored on the instancecontentsummary
    pub fn try_get_content(&self, id: InstanceContentID) -> Option<(&InstanceContentSummary, ContentFolder)> {
        for (folder, state) in &self.content_state {
            if state.generation == id.generation {
                let summaries = state.summaries.as_ref()?;
                let content = summaries.get(id.index)?;
                return Some((content, folder));
            }
        }
        None
    }

    pub fn get_active_content_directories(&self) -> InstanceContentDirectories {
        let content_folders = EnumMap::from_fn(|folder| {
            if folder == ContentFolder::Mods && self.frozen_mods_folder {
                self.root_path.join("original_mods").into()
            } else {
                self.content_state[folder].path.clone()
            }
        });
        InstanceContentDirectories {
            dot_minecraft: self.dot_minecraft_path.clone(),
            content_folders,
        }
    }

    pub async fn load_worlds(
        backend: Arc<BackendState>,
        id: InstanceID,
    ) -> Option<Arc<[InstanceWorldSummary]>> {
        Self::load_worlds_inner(backend, id).await
    }

    fn load_worlds_inner(
        backend: Arc<BackendState>,
        id: InstanceID,
    ) -> futures::future::BoxFuture<'static, Option<Arc<[InstanceWorldSummary]>>> {
        async move {
            let mut await_pending: Option<KeepAliveNotifySignalHandle> = None;

            let (future, keep_alive) = loop {
                if let Some(pending) = await_pending {
                    pending.await_notification().await;
                }

                let mut guard = backend.instance_state.write();
                let this = guard.instances.get_mut(id)?;

                if let Some(pending) = &this.pending_worlds_load && !pending.is_notified() {
                    await_pending = Some(pending.clone());
                    continue;
                }

                let mut file_watching = backend.file_watching.write();
                file_watching.watch_filesystem(this.dot_minecraft_path.clone(), WatchTarget::InstanceDotMinecraftDir {
                    id: this.id,
                });
                file_watching.watch_filesystem(this.saves_path.clone(), WatchTarget::InstanceSavesDir {
                    id: this.id,
                });

                let (all_dirty, dirty_paths) = this.dirty_worlds.take();
                let saves_path = this.saves_path.clone();
                let future = if let Some(last) = &this.worlds && !all_dirty {
                    if !dirty_paths.is_empty() {
                        let last = last.clone();
                        tokio::task::spawn_blocking(move || {
                            Self::load_worlds_dirty(&saves_path, dirty_paths, last)
                        })
                    } else {
                        return Some(last.clone());
                    }
                } else {
                    tokio::task::spawn_blocking(move || {
                        Self::load_worlds_all(&saves_path)
                    })
                };

                let keep_alive = KeepAliveNotifySignal::new();
                this.pending_worlds_load = Some(keep_alive.create_handle());
                this.worlds_state.load_started();

                break (future, keep_alive);
            };

            let worlds = future.await.unwrap();

            let mut guard = backend.instance_state.write();
            let this = guard.instances.get_mut(id)?;

            let saves_path = this.saves_path.clone();
            this.worlds = Some(worlds.clone());
            this.worlds_state.load_finished();
            let should_load = this.worlds_state.should_load();
            drop(guard);

            backend.send.send(MessageToFrontend::InstanceWorldsUpdated {
                id,
                worlds: Arc::clone(&worlds)
            });

            // Calculate world folder sizes off the UI thread and push an update when ready.
            let needs_sizes = worlds.iter().any(|w| w.folder_size_bytes.is_none());
            if needs_sizes && !worlds.is_empty() {
                let backend_for_sizes = backend.clone();
                let saves_for_sizes = saves_path.clone();
                let paths: Vec<SafePath> = worlds
                    .iter()
                    .filter(|w| w.folder_size_bytes.is_none())
                    .map(|w| w.relative_path.clone())
                    .collect();
                tokio::task::spawn_blocking(move || {
                    let mut computed: Vec<(SafePath, u64)> = Vec::with_capacity(paths.len());
                    for rel in paths {
                        let full = rel.to_path(&saves_for_sizes);
                        if full.is_dir() {
                            computed.push((rel, crate::worlds::calculate_dir_size(&full)));
                        }
                    }
                    let updated_worlds = {
                        let mut guard = backend_for_sizes.instance_state.write();
                        let Some(inst) = guard.instances.get_mut(id) else {
                            return;
                        };
                        let Some(current) = &inst.worlds else {
                            return;
                        };
                        let mut updated = current.to_vec();
                        let mut changed = false;
                        for (rel, size) in computed {
                            if let Some(w) = updated.iter_mut().find(|w| w.relative_path == rel) {
                                if w.folder_size_bytes != Some(size) {
                                    w.folder_size_bytes = Some(size);
                                    changed = true;
                                }
                            }
                        }
                        if !changed {
                            return;
                        }
                        let arc: Arc<[InstanceWorldSummary]> = updated.into();
                        inst.worlds = Some(Arc::clone(&arc));
                        arc
                    };
                    backend_for_sizes.send.send(MessageToFrontend::InstanceWorldsUpdated {
                        id,
                        worlds: updated_worlds,
                    });
                });
            }

            let mut file_watching = backend.file_watching.write();
            for summary in worlds.iter() {
                let path = summary.path(&saves_path);
                file_watching.watch_filesystem(path.into(), WatchTarget::InstanceWorldDir {
                    id,
                });
            }
            drop(file_watching);

            keep_alive.notify();
            if should_load {
                tokio::task::spawn(Self::load_worlds_inner(backend.clone(), id));
            }
            Some(worlds)
        }.boxed()
    }

    fn load_worlds_all(saves_path: &Path) -> Arc<[InstanceWorldSummary]> {
        let start = Instant::now();
        log::info!("Loading all worlds in {:?}", saves_path);

        let Ok(directory) = std::fs::read_dir(&saves_path) else {
            return [].into();
        };

        let mut summaries = Vec::new();

        for entry in directory {
            let Ok(entry) = entry else {
                log::error!("Error reading directory in saves folder: {:?}", entry.unwrap_err());
                continue;
            };
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }

            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let Some(relative_path) = SafePath::new(file_name) else {
                continue;
            };

            match crate::worlds::load_world_summary(saves_path, relative_path) {
                Ok(summary) => {
                    summaries.push(summary);
                },
                Err(err) => {
                    log::error!("Error loading world summary: {:?}", err);
                },
            }
        }

        summaries.sort_by_key(|s| -s.last_played);
        log::info!("Loaded {} worlds from {:?} in {:?}", summaries.len(), saves_path, start.elapsed());

        summaries.into()
    }

    fn load_worlds_dirty(folder: &Path, dirty: FxHashSet<SafePath>, last: Arc<[InstanceWorldSummary]>) -> Arc<[InstanceWorldSummary]> {
        log::debug!("Loading changed worlds");
        log::trace!("Changed worlds: {:?}", dirty);

        let mut summaries = Vec::with_capacity(last.len() + dirty.len());

        for path in dirty.iter() {
            if !path.to_path(folder).is_dir() {
                continue;
            }

            match crate::worlds::load_world_summary(folder, path.clone()) {
                Ok(summary) => {
                    summaries.push(summary);
                },
                Err(err) => {
                    log::error!("Error loading world summary: {:?}", err);
                },
            }
        }

        for old_summary in &*last {
            if !dirty.contains(&old_summary.relative_path) && old_summary.path(folder).exists() {
                summaries.push(old_summary.clone());
            }
        }

        summaries.sort_by_key(|s| -s.last_played);

        summaries.into()
    }

    pub async fn load_servers(
        backend: Arc<BackendState>,
        id: InstanceID,
    ) -> Option<Arc<[InstanceServerSummary]>> {
        Self::load_servers_inner(backend, id).await
    }

    pub async fn refresh_worlds(backend: Arc<BackendState>, id: InstanceID) {
        {
            let mut guard = backend.instance_state.write();
            let Some(instance) = guard.instances.get_mut(id) else {
                return;
            };
            instance.mark_world_dirty(&backend, FolderChanges::all_dirty(), true);
        }
    }

    pub async fn rename_world(
        backend: Arc<BackendState>,
        id: InstanceID,
        relative_path: SafePath,
        new_name: Arc<str>,
    ) {
        let saves_path = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            if instance.status() != InstanceStatus::NotRunning {
                backend.send.send_error("Cannot rename a world while the instance is running.");
                return;
            }
            instance.saves_path.clone()
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::worlds::rename_world(&saves_path, &relative_path, &new_name)
        })
        .await;

        match result {
            Ok(Ok(())) => {
                backend.send.send_success("World renamed.");
                let mut guard = backend.instance_state.write();
                if let Some(instance) = guard.instances.get_mut(id) {
                    instance.mark_world_dirty(&backend, FolderChanges::all_dirty(), true);
                }
            },
            Ok(Err(err)) => {
                log::error!("Error renaming world: {err:?}");
                backend.send.send_error(format!("Failed to rename world: {err}"));
            },
            Err(err) => {
                log::error!("Rename world task panicked: {err:?}");
                backend.send.send_error("Failed to rename world.");
            },
        }
    }

    pub async fn delete_world(
        backend: Arc<BackendState>,
        id: InstanceID,
        relative_path: SafePath,
        move_to_trash: bool,
    ) {
        let saves_path = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            if instance.status() != InstanceStatus::NotRunning {
                backend.send.send_error("Cannot delete a world while the instance is running.");
                return;
            }
            instance.saves_path.clone()
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::worlds::delete_world(&saves_path, &relative_path, move_to_trash)
        })
        .await;

        match result {
            Ok(Ok(())) => {
                backend.send.send_success(if move_to_trash {
                    "World moved to recycle bin / trash."
                } else {
                    "World deleted."
                });
                let mut guard = backend.instance_state.write();
                if let Some(instance) = guard.instances.get_mut(id) {
                    instance.mark_world_dirty(&backend, FolderChanges::all_dirty(), true);
                }
            },
            Ok(Err(err)) => {
                log::error!("Error deleting world: {err:?}");
                backend.send.send_error(format!("Failed to delete world: {err}"));
            },
            Err(err) => {
                log::error!("Delete world task panicked: {err:?}");
                backend.send.send_error("Failed to delete world.");
            },
        }
    }

    pub async fn copy_screenshot_to_clipboard(
        backend: Arc<BackendState>,
        id: InstanceID,
        filename: Arc<str>,
        result_tx: tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        let screenshots_dir = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                let _ = result_tx.send(Err("Instance not found.".to_string()));
                return;
            };
            instance.dot_minecraft_path.join("screenshots")
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::screenshots::copy_screenshot_to_clipboard(&screenshots_dir, &filename)
        })
        .await;

        match result {
            Ok(Ok(())) => {
                let _ = result_tx.send(Ok(()));
            },
            Ok(Err(err)) => {
                log::error!("Error copying screenshot to clipboard: {err:?}");
                let _ = result_tx.send(Err(err.to_string()));
            },
            Err(err) => {
                log::error!("Copy screenshot task panicked: {err:?}");
                let _ = result_tx.send(Err("Failed to copy screenshot.".to_string()));
            },
        }
    }

    pub async fn reveal_screenshot(
        backend: Arc<BackendState>,
        id: InstanceID,
        filename: Arc<str>,
    ) {
        let screenshots_dir = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            instance.dot_minecraft_path.join("screenshots")
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::screenshots::reveal_screenshot(&screenshots_dir, &filename)
        })
        .await;

        match result {
            Ok(Ok(())) => {},
            Ok(Err(err)) => {
                log::error!("Error revealing screenshot: {err:?}");
                backend.send.send_error(format!("Failed to open folder: {err}"));
            },
            Err(err) => {
                log::error!("Reveal screenshot task panicked: {err:?}");
                backend.send.send_error("Failed to open folder.");
            },
        }
    }

    pub async fn delete_screenshot(
        backend: Arc<BackendState>,
        id: InstanceID,
        filename: Arc<str>,
        move_to_trash: bool,
        result_tx: tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        let screenshots_dir = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                let _ = result_tx.send(Err("Instance not found.".to_string()));
                return;
            };
            instance.dot_minecraft_path.join("screenshots")
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::screenshots::delete_screenshot(&screenshots_dir, &filename, move_to_trash)
        })
        .await;

        match result {
            Ok(Ok(())) => {
                let _ = result_tx.send(Ok(()));
            },
            Ok(Err(err)) => {
                log::error!("Error deleting screenshot: {err:?}");
                let _ = result_tx.send(Err(err.to_string()));
            },
            Err(err) => {
                log::error!("Delete screenshot task panicked: {err:?}");
                let _ = result_tx.send(Err("Failed to delete screenshot.".to_string()));
            },
        }
    }

    pub async fn import_world(
        backend: Arc<BackendState>,
        id: InstanceID,
        source: PathBuf,
    ) {
        let saves_path = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            if instance.status() != InstanceStatus::NotRunning {
                backend.send.send_error("Cannot import a world while the instance is running.");
                return;
            }
            instance.saves_path.clone()
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::worlds::import_world(&saves_path, &source)
        })
        .await;

        match result {
            Ok(Ok(folder_name)) => {
                backend.send.send_success(format!("Imported world as \"{folder_name}\"."));
                let mut guard = backend.instance_state.write();
                if let Some(instance) = guard.instances.get_mut(id) {
                    instance.mark_world_dirty(&backend, FolderChanges::all_dirty(), true);
                }
            },
            Ok(Err(err)) => {
                log::error!("Error importing world: {err:?}");
                backend.send.send_error(format!("Failed to import world: {err}"));
            },
            Err(err) => {
                log::error!("Import world task panicked: {err:?}");
                backend.send.send_error("Failed to import world.");
            },
        }
    }

    pub async fn refresh_servers(backend: Arc<BackendState>, id: InstanceID) {
        let ips: Vec<Arc<str>> = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            instance
                .servers
                .as_ref()
                .map(|s| s.iter().map(|srv| srv.ip.clone()).collect())
                .unwrap_or_default()
        };
        if !ips.is_empty() {
            backend.server_list_pinger.clear_cache_for_servers(&ips);
        }
        let mut guard = backend.instance_state.write();
        if let Some(instance) = guard.instances.get_mut(id) {
            instance.mark_servers_dirty(&backend, true);
        }
    }

    pub async fn add_server(
        backend: Arc<BackendState>,
        id: InstanceID,
        name: Arc<str>,
        ip: Arc<str>,
        accept_textures: Option<bool>,
    ) {
        let server_dat_path = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            if instance.status() != InstanceStatus::NotRunning {
                backend.send.send_error("Cannot add a server while the instance is running.");
                return;
            }
            instance.server_dat_path.clone()
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::servers::add_server(&server_dat_path, &name, &ip, accept_textures)
        })
        .await;

        match result {
            Ok(Ok(_)) => {
                backend.send.send_success("Server added.");
                let dot_mc = {
                    let mut guard = backend.instance_state.write();
                    if let Some(instance) = guard.instances.get_mut(id) {
                        instance.mark_servers_dirty(&backend, true);
                        Some(instance.dot_minecraft_path.clone())
                    } else {
                        None
                    }
                };
                if let Some(dot_mc) = dot_mc {
                    backend.sync_servers_from_instance(&dot_mc);
                }
            },
            Ok(Err(err)) => {
                log::error!("Error adding server: {err:?}");
                backend.send.send_error(format!("Failed to add server: {err}"));
            },
            Err(err) => {
                log::error!("Add server task panicked: {err:?}");
                backend.send.send_error("Failed to add server.");
            },
        }
    }

    pub async fn edit_server(
        backend: Arc<BackendState>,
        id: InstanceID,
        index: usize,
        name: Arc<str>,
        ip: Arc<str>,
        accept_textures: Option<bool>,
    ) {
        let server_dat_path = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            if instance.status() != InstanceStatus::NotRunning {
                backend.send.send_error("Cannot edit a server while the instance is running.");
                return;
            }
            instance.server_dat_path.clone()
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::servers::edit_server(&server_dat_path, index, &name, &ip, accept_textures)
        })
        .await;

        match result {
            Ok(Ok(())) => {
                backend.send.send_success("Server updated.");
                let dot_mc = {
                    let mut guard = backend.instance_state.write();
                    if let Some(instance) = guard.instances.get_mut(id) {
                        instance.mark_servers_dirty(&backend, true);
                        Some(instance.dot_minecraft_path.clone())
                    } else {
                        None
                    }
                };
                if let Some(dot_mc) = dot_mc {
                    backend.sync_servers_from_instance(&dot_mc);
                }
            },
            Ok(Err(err)) => {
                log::error!("Error editing server: {err:?}");
                backend.send.send_error(format!("Failed to edit server: {err}"));
            },
            Err(err) => {
                log::error!("Edit server task panicked: {err:?}");
                backend.send.send_error("Failed to edit server.");
            },
        }
    }

    pub async fn delete_server(
        backend: Arc<BackendState>,
        id: InstanceID,
        index: usize,
    ) {
        let server_dat_path = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            if instance.status() != InstanceStatus::NotRunning {
                backend.send.send_error("Cannot delete a server while the instance is running.");
                return;
            }
            instance.server_dat_path.clone()
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::servers::delete_server(&server_dat_path, index)
        })
        .await;

        match result {
            Ok(Ok(())) => {
                backend.send.send_success("Server deleted.");
                let dot_mc = {
                    let mut guard = backend.instance_state.write();
                    if let Some(instance) = guard.instances.get_mut(id) {
                        instance.mark_servers_dirty(&backend, true);
                        Some(instance.dot_minecraft_path.clone())
                    } else {
                        None
                    }
                };
                if let Some(dot_mc) = dot_mc {
                    backend.sync_servers_from_instance(&dot_mc);
                }
            },
            Ok(Err(err)) => {
                log::error!("Error deleting server: {err:?}");
                backend.send.send_error(format!("Failed to delete server: {err}"));
            },
            Err(err) => {
                log::error!("Delete server task panicked: {err:?}");
                backend.send.send_error("Failed to delete server.");
            },
        }
    }

    pub async fn reorder_servers(
        backend: Arc<BackendState>,
        id: InstanceID,
        from_index: usize,
        to_index: usize,
    ) {
        let server_dat_path = {
            let guard = backend.instance_state.read();
            let Some(instance) = guard.instances.get(id) else {
                return;
            };
            if instance.status() != InstanceStatus::NotRunning {
                backend.send.send_error("Cannot reorder servers while the instance is running.");
                return;
            }
            instance.server_dat_path.clone()
        };

        let result = tokio::task::spawn_blocking(move || {
            crate::servers::reorder_servers(&server_dat_path, from_index, to_index)
        })
        .await;

        match result {
            Ok(Ok(true)) => {
                let dot_mc = {
                    let mut guard = backend.instance_state.write();
                    if let Some(instance) = guard.instances.get_mut(id) {
                        instance.mark_servers_dirty(&backend, true);
                        Some(instance.dot_minecraft_path.clone())
                    } else {
                        None
                    }
                };
                if let Some(dot_mc) = dot_mc {
                    backend.sync_servers_from_instance(&dot_mc);
                }
            },
            Ok(Ok(false)) => {},
            Ok(Err(err)) => {
                log::error!("Error while reordering servers.dat: {err:?}");
                backend.send.send_error(format!("Error while reordering servers.dat: {err}"));
            },
            Err(err) => {
                log::error!("Reorder servers task panicked: {err:?}");
                backend.send.send_error("Error while reordering servers.dat.");
            },
        }
    }

    fn load_servers_inner(
        backend: Arc<BackendState>,
        id: InstanceID,
    ) -> futures::future::BoxFuture<'static, Option<Arc<[InstanceServerSummary]>>> {
        async move {
            let mut await_pending: Option<KeepAliveNotifySignalHandle> = None;

            let (future, keep_alive) = loop {
                if let Some(pending) = await_pending {
                    pending.await_notification().await;
                }

                let mut guard = backend.instance_state.write();
                let this = guard.instances.get_mut(id)?;

                if let Some(pending) = &this.pending_servers_load && !pending.is_notified() {
                    await_pending = Some(pending.clone());
                    continue;
                }

                let mut file_watching = backend.file_watching.write();
                file_watching.watch_filesystem(this.dot_minecraft_path.clone(), WatchTarget::InstanceDotMinecraftDir {
                    id: this.id,
                });

                let future = if let Some(last) = &this.servers && !this.dirty_servers {
                    return Some(last.clone());
                } else {
                    let server_dat_path = this.server_dat_path.clone();
                    let backend = backend.clone();
                    let instance_id = this.id;
                    let version = this.configuration.get().minecraft_version;
                    tokio::task::spawn_blocking(move || {
                        Self::load_servers_all(&server_dat_path, &backend, version, instance_id)
                    })
                };

                let keep_alive = KeepAliveNotifySignal::new();
                this.pending_servers_load = Some(keep_alive.create_handle());
                this.servers_state.load_started();

                this.dirty_servers = false;

                break (future, keep_alive);
            };

            let servers = future.await.unwrap();

            let mut guard = backend.instance_state.write();
            let this = guard.instances.get_mut(id)?;

            this.servers = Some(servers.clone());
            this.servers_state.load_finished();
            let should_load = this.servers_state.should_load();
            drop(guard);

            backend.send.send(MessageToFrontend::InstanceServersUpdated {
                id,
                servers: Arc::clone(&servers)
            });

            keep_alive.notify();
            if should_load {
                tokio::task::spawn(Self::load_servers_inner(backend, id));
            }
            Some(servers)
        }.boxed()
    }

    fn load_servers_all(server_dat_path: &Path, backend: &Arc<BackendState>, version: Ustr, instance: InstanceID) -> Arc<[InstanceServerSummary]> {
        let start = Instant::now();
        log::info!("Loading servers from {:?}", server_dat_path);

        if !server_dat_path.is_file() {
            return Arc::from([]);
        }

        let result: Arc<[InstanceServerSummary]> = match load_servers_summary(&server_dat_path, backend, version, instance) {
            Ok(summaries) => summaries.into(),
            Err(err) => {
                log::error!("Error loading servers: {:?}", err);
                Arc::from([])
            },
        };
        log::info!("Loaded {} servers from {:?} in {:?}", result.len(), server_dat_path, start.elapsed());

        result
    }

    pub async fn load_content(
        backend: Arc<BackendState>,
        id: InstanceID,
        content_folder: ContentFolder,
    ) -> Option<Arc<[InstanceContentSummary]>> {
        Self::load_content_inner(backend, id, content_folder).await
    }

    fn load_content_inner(
        backend: Arc<BackendState>,
        id: InstanceID,
        content_folder: ContentFolder,
    ) -> futures::future::BoxFuture<'static, Option<Arc<[InstanceContentSummary]>>> {
        async move {
            let mut await_pending: Option<KeepAliveNotifySignalHandle> = None;

            let (future, keep_alive) = loop {
                if let Some(pending) = await_pending {
                    pending.await_notification().await;
                }

                let mut guard = backend.instance_state.write();
                let this = guard.instances.get_mut(id)?;
                let state = &mut this.content_state[content_folder];

                if let Some(pending) = &state.pending_load && !pending.is_notified() {
                    await_pending = Some(pending.clone());
                    continue;
                }

                let mut file_watching = backend.file_watching.write();
                file_watching.watch_filesystem(this.dot_minecraft_path.clone(), WatchTarget::InstanceDotMinecraftDir {
                    id: this.id,
                });
                file_watching.watch_filesystem(state.path.clone(), WatchTarget::InstanceContentDir {
                    id: this.id,
                    folder: content_folder
                });

                let (all_dirty, dirty_paths) = state.dirty_paths.take();
                let folder = if content_folder == ContentFolder::Mods && this.frozen_mods_folder {
                    this.root_path.join("original_mods").into()
                } else {
                    state.path.clone()
                };

                let future = if let Some(last) = &state.summaries && !all_dirty {
                    if !dirty_paths.is_empty() {
                        let mod_metadata_manager = backend.mod_metadata_manager.clone();
                        let mod_sources = this.mod_sources.get().clone();
                        let last = last.clone();
                        let config = this.configuration.get();
                        let for_loader = config.loader;
                        let for_version = config.minecraft_version;
                        tokio::task::spawn_blocking(move || {
                            Self::load_content_dirty(&folder, content_folder, dirty_paths, mod_metadata_manager, mod_sources, last, for_loader, for_version)
                        })
                    } else {
                        return Some(last.clone());
                    }
                } else {
                    let mod_metadata_manager = backend.mod_metadata_manager.clone();
                    let mod_sources = this.mod_sources.get().clone();
                    let config = this.configuration.get();
                    let for_loader = config.loader;
                    let for_version = config.minecraft_version;
                    tokio::task::spawn_blocking(move || {
                        Self::load_content_all(&folder, content_folder, mod_metadata_manager, mod_sources, for_loader, for_version)
                    })
                };

                let keep_alive = KeepAliveNotifySignal::new();
                state.pending_load = Some(keep_alive.create_handle());
                state.load_state.load_started();

                break (future, keep_alive);
            };

            let mut result = future.await.unwrap();

            let mut guard = backend.instance_state.write();
            let this = guard.instances.get_mut(id)?;
            let state = &mut this.content_state[content_folder];

            this.content_generation = this.content_generation.wrapping_add(1);
            state.generation = this.content_generation;
            for (index, summary) in result.iter_mut().enumerate() {
                summary.id = InstanceContentID {
                    index,
                    generation: state.generation,
                };
            }

            if content_folder == ContentFolder::Shaders && !result.is_empty() && !this.configuration.get().show_shader_tab {
                this.configuration.modify(|config| {
                    config.show_shader_tab = true;
                });
            } else if content_folder == ContentFolder::Mods && !this.configuration.get().show_shader_tab {
                let mut has_shader_mod = false;
                'out: for summary in &result {
                    if let Some(id) = summary.content_summary.id.as_deref() {
                        if crate::KNOWN_SHADER_MODS.contains(&id) {
                            has_shader_mod = true;
                            break 'out;
                        }
                    }
                    if let Some(modpack_files) = summary.content_summary.extra.modpack_files() {
                        for modpack_file in modpack_files.iter() {
                            if let Some(summary) = &modpack_file.summary {
                                if let Some(id) = summary.id.as_deref() {
                                    if crate::KNOWN_SHADER_MODS.contains(&id) {
                                        has_shader_mod = true;
                                        break 'out;
                                    }
                                }
                            }
                        }
                    }
                }
                if has_shader_mod {
                    this.configuration.modify(|config| {
                        config.show_shader_tab = true;
                    });
                }
            }

            let result: Arc<[InstanceContentSummary]> = result.into();
            state.summaries = Some(result.clone());
            state.pending_load = None;
            state.load_state.load_finished();
            let should_load = state.load_state.should_load();
            drop(guard);

            backend.send.send(MessageToFrontend::InstanceContentUpdated {
                id,
                content_folder,
                content: Arc::clone(&result)
            });

            keep_alive.notify();
            if should_load {
                tokio::task::spawn(Self::load_content_inner(backend, id, content_folder));
            }
            Some(result)
        }.boxed()
    }

    fn load_content_all(
        folder: &Path,
        content_folder: ContentFolder,
        mod_metadata_manager: Arc<ModMetadataManager>,
        instance_mod_sources: InstanceModSources,
        for_loader: Loader,
        for_version: Ustr
    ) -> Vec<InstanceContentSummary> {
        let start = Instant::now();
        log::info!("Loading all content from {:?}", folder);

        let Ok(directory) = std::fs::read_dir(folder) else {
            return Vec::new();
        };

        let relative_paths: Vec<SafePath> = directory
            .filter_map(|entry| {
                let Ok(entry) = entry else {
                    log::error!("Error reading file in content folder: {:?}", entry.unwrap_err());
                    return None;
                };
                let file_name = entry.file_name();
                let file_name = file_name.to_str()?;
                SafePath::new(file_name)
            })
            .collect();

        let mut summaries: Vec<InstanceContentSummary> = relative_paths
            .into_par_iter()
            .filter_map(|relative_path| {
                create_instance_content_summary(
                    folder,
                    content_folder,
                    relative_path,
                    &mod_metadata_manager,
                    &instance_mod_sources,
                    for_loader,
                    for_version,
                )
            })
            .collect();

        summaries.sort_by(|a, b| {
            a.content_summary.id.cmp(&b.content_summary.id)
                .then_with(|| lexical_sort::natural_lexical_cmp(&a.filename, &b.filename))
        });

        mod_metadata_manager.write_changes();
        log::info!(
            "Loaded {} {:?} items from {:?} in {:?}",
            summaries.len(),
            content_folder,
            folder,
            start.elapsed()
        );

        summaries
    }

    fn load_content_dirty(
        folder: &Path,
        content_folder: ContentFolder,
        dirty: FxHashSet<SafePath>,
        mod_metadata_manager: Arc<ModMetadataManager>,
        instance_mod_sources: InstanceModSources,
        last: Arc<[InstanceContentSummary]>,
        for_loader: Loader,
        for_version: Ustr,
    ) -> Vec<InstanceContentSummary> {
        let start = Instant::now();
        log::debug!("Loading changed content");
        log::trace!("Changed content: {:?}", dirty);

        let mut alternative_dirty = HashSet::with_capacity(dirty.len());
        let dirty_vec: Vec<SafePath> = dirty.iter().cloned().collect();
        for path in &dirty_vec {
            alternative_dirty.insert(path.with_toggled_extension("disabled"));
        }

        let mut summaries: Vec<InstanceContentSummary> = dirty_vec
            .into_par_iter()
            .filter_map(|path| {
                let alternate_path = path.with_toggled_extension("disabled");
                if let Some(summary) = create_instance_content_summary(folder, content_folder, path, &mod_metadata_manager, &instance_mod_sources, for_loader, for_version) {
                    return Some(summary);
                }
                if !dirty.contains(&alternate_path) {
                    return create_instance_content_summary(folder, content_folder, alternate_path, &mod_metadata_manager, &instance_mod_sources, for_loader, for_version);
                }
                None
            })
            .collect();

        for old_summary in &*last {
            if !dirty.contains(&old_summary.relative_path) && !alternative_dirty.contains(&old_summary.relative_path) {
                if old_summary.content_folder == content_folder && old_summary.relative_path.to_path(folder).exists() {
                    summaries.push(old_summary.clone());
                }
            }
        }

        summaries.sort_by(|a, b| {
            a.content_summary.id.cmp(&b.content_summary.id)
                .then_with(|| lexical_sort::natural_lexical_cmp(&a.filename, &b.filename))
        });

        mod_metadata_manager.write_changes();
        log::info!(
            "Refreshed {} {:?} items ({} dirty) in {:?} in {:?}",
            summaries.len(),
            content_folder,
            dirty.len(),
            folder,
            start.elapsed()
        );

        summaries
    }

    pub fn load_from_folder(path: impl AsRef<Path>) -> Result<Self, InstanceLoadError> {
        let path = path.as_ref();
        log::info!("Loading instance from {:?}", path);

        if !path.is_dir() {
            return Err(InstanceLoadError::NotADirectory);
        }

        let info_path: Arc<Path> = path.join("info_v1.json").into();

        let instance_info = if !info_path.exists() && let Some(fallback) = launcher_import::try_load_from_other_launcher_formats(&path) {
            Persistent::load_or(info_path.clone(), fallback)
        } else {
            Persistent::try_load(info_path.clone())?
        };
        let stats = Persistent::load(path.join("stats_v1.json").into());
        let mod_profiles = Persistent::load(path.join("mod_profiles_v1.json").into());
        let mod_sources = Persistent::load(path.join("mod_sources_v1.json").into());

        let mut dot_minecraft_path = path.to_owned();
        dot_minecraft_path.push(".minecraft");

        let saves_path = dot_minecraft_path.join("saves");
        let server_dat_path = dot_minecraft_path.join("servers.dat");

        let content_state = enum_map::EnumMap::from_fn(|content_type: ContentFolder| {
            ContentFolderState::new(dot_minecraft_path.join(content_type.folder_name()).into())
        });

        let icon_path = path.join("icon.png");
        let icon = std::fs::read(icon_path).ok().map(|v| v.into());

        Ok(Self {
            id: InstanceID::dangling(),
            root_path: path.into(),
            dot_minecraft_path: dot_minecraft_path.into(),
            server_dat_path: server_dat_path.into(),
            saves_path: saves_path.into(),
            name: path.file_name().unwrap().to_string_lossy().into_owned().into(),
            icon,
            configuration: instance_info,
            stats,
            mod_profiles,
            mod_sources,
            mod_profile_lock: Arc::new(tokio::sync::Mutex::new(())),

            launch_keepalive: None,
            processes: Vec::new(),
            closing_processes: Vec::new(),
            session_started_at: None,
            discord_session_start_unix_secs: None,
            discord_rpc_suppressed: false,

            worlds_state: BridgeDataLoadState::default(),
            dirty_worlds: FolderChanges::all_dirty(),
            pending_worlds_load: None,
            worlds: None,

            servers_state: BridgeDataLoadState::default(),
            dirty_servers: true,
            pending_servers_load: None,
            servers: None,

            content_generation: 0,

            frozen_mods_folder: false,
            content_state,
        })
    }

    pub fn mark_world_dirty(&mut self, backend: &Arc<BackendState>, changes: FolderChanges, reload: bool) {
        if changes.is_empty() {
            return;
        }

        changes.apply_to(&mut self.dirty_worlds);

        self.worlds_state.set_dirty();
        if reload && self.worlds_state.should_load() {
            tokio::task::spawn(Self::load_worlds_inner(backend.clone(), self.id));
        }
    }

    pub fn mark_servers_dirty(&mut self, backend: &Arc<BackendState>, reload: bool) {
        if self.dirty_servers {
            return;
        }
        self.dirty_servers = true;

        self.servers_state.set_dirty();
        if reload && self.servers_state.should_load() {
            tokio::task::spawn(Self::load_servers_inner(backend.clone(), self.id));
        }
    }

    pub fn mark_content_dirty(&mut self, backend: &Arc<BackendState>, content_folder: ContentFolder, mut changes: FolderChanges, reload: bool) {
        if changes.is_empty() {
            return;
        }
        let state = &mut self.content_state[content_folder];

        if state.dirty_paths.is_all_dirty() {
            return;
        }

        let (all_dirty, paths) = changes.take();

        if all_dirty {
            state.dirty_paths.dirty_all();
        } else {
            let mut total_aux_paths = 0;
            for path in &paths {
                if let Some(filename) = path.file_name() {
                    if filename.ends_with(".aux.json") {
                        total_aux_paths += 1;
                        continue;
                    }
                }

                state.dirty_paths.dirty_path(path.clone());
            }

            if total_aux_paths > 0 {
                let mut used_aux_paths = FxHashSet::default();
                if let Some(summaries) = &state.summaries {
                    for summary in summaries.iter() {
                        let Some(aux_path) = crate::fs::pandora_relative_aux_path_for_content(&summary) else {
                            continue;
                        };
                        if paths.contains(&aux_path) {
                            used_aux_paths.insert(aux_path);
                            state.dirty_paths.dirty_path(summary.relative_path.clone());
                        }
                    }
                }
                if used_aux_paths.len() < total_aux_paths {
                    state.dirty_paths.dirty_all();
                }
            }
        }

        state.load_state.set_dirty();
        if reload && state.load_state.should_load() {
            tokio::task::spawn(Self::load_content_inner(backend.clone(), self.id, content_folder));
        }
    }

    pub fn copy_basic_attributes_from(&mut self, new: Self) {
        assert_eq!(new.id, InstanceID::dangling());

        self.root_path = new.root_path;
        self.name = new.name;
        self.configuration = new.configuration;
        self.mod_profiles = new.mod_profiles;
        self.mod_sources = new.mod_sources;
    }

    pub fn update_session(&mut self) {
        let running = !self.processes.is_empty();
        if running {
            if self.session_started_at.is_some() {
                return;
            }

            self.session_started_at = Some(Instant::now());
            let now = unix_time_ms_now();
            self.discord_session_start_unix_secs = now
                .map(|ms| (ms.max(0) as u64) / 1000)
                .or_else(|| SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs()));
            self.stats.modify(|stats| {
                stats.session_count = stats.session_count.saturating_add(1);
                stats.last_played_unix_ms = now;
            });
        } else {
            self.discord_session_start_unix_secs = None;
            self.discord_rpc_suppressed = false;
            let Some(started_at) = self.session_started_at.take() else {
                return;
            };

            let elapsed = started_at.elapsed().as_secs();
            self.stats.modify(|stats| {
                stats.total_playtime_secs = stats.total_playtime_secs.saturating_add(elapsed);
            });
        }
    }

    pub fn playtime(&mut self) -> InstancePlaytime {
        let stats = self.stats.get().clone();
        let current_session_secs = self.session_started_at
            .map(|started_at| started_at.elapsed().as_secs())
            .unwrap_or(0);

        InstancePlaytime {
            total_secs: stats.total_playtime_secs.saturating_add(current_session_secs),
            current_session_secs,
            last_played_unix_ms: stats.last_played_unix_ms,
        }
    }

    pub fn has_active_session(&self) -> bool {
        self.session_started_at.is_some()
    }

    pub fn status(&self) -> InstanceStatus {
        if !self.processes.is_empty() {
            InstanceStatus::Running
        } else if !self.closing_processes.is_empty() {
            InstanceStatus::Stopping
        } else if let Some(keepalive) = &self.launch_keepalive && keepalive.is_alive() {
            InstanceStatus::Launching
        } else {
            InstanceStatus::NotRunning
        }
    }

    pub fn create_modify_message(&mut self) -> MessageToFrontend {
        MessageToFrontend::InstanceModified {
            id: self.id,
            name: self.name,
            icon: self.icon.clone(),
            root_path: self.resolve_real_root_path(),
            dot_minecraft_folder: self.dot_minecraft_path.clone(),
            configuration: self.configuration.get().clone(),
            playtime: self.playtime(),
            status: self.status(),
        }
    }

    pub fn resolve_real_root_path(&self) -> Arc<Path> {
        #[cfg(windows)]
        if let Ok(target) = junction::get_target(&self.root_path) {
            return target.into();
        };

        if let Ok(target) = std::fs::read_link(&self.root_path) {
            target.into()
        } else {
            self.root_path.clone()
        }
    }
}

fn unix_time_ms_now() -> Option<i64> {
    let duration = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(duration.as_millis()).ok()
}

fn create_instance_content_summary(folder: &Path, folder_type: ContentFolder, relative_path: SafePath, mod_metadata_manager: &Arc<ModMetadataManager>, instance_mod_sources: &InstanceModSources, for_loader: Loader, for_version: Ustr) -> Option<InstanceContentSummary> {
    let path = relative_path.to_path(folder);
    if !path.is_file() {
        // Special case for loading a resourcepack folder
        if let Ok(pack_mcmeta_bytes) = std::fs::read(path.join("pack.mcmeta")) {
            let pack_png_bytes = std::fs::read(path.join("pack.png")).ok();
            return try_load_resourcepack_folder(&pack_mcmeta_bytes, pack_png_bytes.as_deref(), relative_path);
        }

        return None;
    }
    let Some(filename) = relative_path.file_name() else {
        return None;
    };
    if filename.starts_with(".pandora.") {
        return None;
    }
    let enabled = if filename.ends_with(".jar.disabled") || filename.ends_with(".mrpack.disabled") || filename.ends_with(".zip.disabled") {
        false
    } else if filename.ends_with(".jar") || filename.ends_with(".mrpack") || filename.ends_with(".zip") {
        true
    } else {
        log::trace!("Skipping content file {}, unknown extension", filename);
        return None;
    };
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(_) => return None,
    };
    let modified_unix_ms = {
        let mut time = SystemTime::UNIX_EPOCH;
        if let Ok(created) = metadata.created() {
            time = time.max(created);
        }
        if let Ok(modified) = metadata.modified() {
            time = time.max(modified);
        }
        time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis().min(u64::MAX as u128) as u64
    };

    let summary = mod_metadata_manager.get_path_cached(&path, Some(metadata));

    let filename_without_disabled = if !enabled {
        &filename[..filename.len()-".disabled".len()]
    } else {
        filename
    };

    let filename: Arc<str> = filename.into();

    let mut hasher = DefaultHasher::new();
    filename_without_disabled.hash(&mut hasher);
    let filename_hash = hasher.finish();

    let global_source = mod_metadata_manager.read_content_sources().get(&summary.hash);
    let content_source = instance_mod_sources.resolve(&summary.hash, &global_source);

    let lowercase_search_keys = summary.id.as_ref().map(lowercase_arc).into_iter()
        .chain(summary.name.as_ref().map(lowercase_arc).into_iter())
        .chain(std::iter::once(lowercase_arc(&filename)))
        .collect();

    let disabled_children = read_disabled_children_for(folder, &summary, &relative_path).unwrap_or_default();

    let update_status = mod_metadata_manager.updates.read().get(&ContentUpdateKey {
        hash: summary.hash,
        loader: for_loader,
        version: for_version,
    }).map(ContentUpdateAction::to_status).unwrap_or(ContentUpdateStatus::Unknown);

    Some(InstanceContentSummary {
        content_summary: summary,
        id: InstanceContentID::dangling(),
        lowercase_search_keys,
        filename,
        filename_hash,
        modified_unix_ms,
        content_folder: folder_type,
        relative_path,
        can_toggle: true,
        enabled,
        content_source,
        update: ContentUpdateContext::new(update_status, for_loader, for_version.as_str()),
        disabled_children: Arc::new(disabled_children),
    })
}

fn lowercase_arc(s: &Arc<str>) -> Arc<str> {
    let lowercase = s.to_lowercase();
    if lowercase == &**s {
        return s.clone();
    } else {
        return lowercase.into();
    }
}

fn try_load_resourcepack_folder(pack_mcmeta_bytes: &[u8], pack_png_bytes: Option<&[u8]>, relative_path: SafePath) -> Option<InstanceContentSummary> {
    let Some(filename) = relative_path.file_name() else {
        return None;
    };

    let summary = ModMetadataManager::create_resource_pack(pack_mcmeta_bytes, pack_png_bytes)?;

    let mut hasher = DefaultHasher::new();
    filename.hash(&mut hasher);
    let filename_hash = hasher.finish();

    let filename: Arc<str> = filename.into();

    let lowercase_search_keys = summary.id.as_ref().map(lowercase_arc).into_iter()
        .chain(summary.name.as_ref().map(lowercase_arc).into_iter())
        .chain(std::iter::once(lowercase_arc(&filename)))
        .collect();

    return Some(InstanceContentSummary {
        content_summary: summary,
        id: InstanceContentID::dangling(),
        lowercase_search_keys,
        filename,
        filename_hash,
        modified_unix_ms: 0,
        content_folder: ContentFolder::ResourcePacks,
        relative_path,
        can_toggle: false,
        enabled: true,
        content_source: schema::content::ContentSource::Manual,
        update: ContentUpdateContext::new(ContentUpdateStatus::ManualInstall, Loader::Vanilla, ""),
        disabled_children: Default::default(),
    });
}

fn read_disabled_children_for(
    folder: &Path,
    summary: &ContentSummary,
    relative_path: &SafePath,
) -> Option<AuxDisabledChildren> {
    let aux_path = crate::fs::pandora_relative_aux_path(&summary.id, &summary.name, relative_path)?;
    let aux: AuxiliaryContentMeta = crate::fs::read_json(&aux_path.to_path(folder)).ok()?;
    Some(aux.disabled_children)
}

fn load_servers_summary(server_dat_path: &Path, backend: &Arc<BackendState>, version: Ustr, instance: InstanceID) -> anyhow::Result<Vec<InstanceServerSummary>> {
    let raw_servers = crate::servers::list_raw_servers(server_dat_path)?;
    let mut summaries = Vec::with_capacity(raw_servers.len());

    for server in raw_servers {
        let ip: Arc<str> = server.ip.as_str().into();
        let (pinging, status, ping) = if server.hidden {
            (false, None, None)
        } else {
            match ServerListPinger::load_status(backend, ip.clone(), version, instance) {
                PingResult::Pinging => (true, None, None),
                PingResult::Loaded { status, ping } => (false, Some(status), ping),
                PingResult::Error => (false, None, None),
            }
        };

        let mut icon: Option<UniqueBytes> = if let Some(status) = &status
            && let Some(icon) = &status.favicon
            && let Some(base64) = icon.strip_prefix("data:image/png;base64,")
        {
            base64::engine::general_purpose::STANDARD.decode(base64.replace('\n', "")).map(UniqueBytes::from).ok()
        } else {
            None
        };

        if icon.is_none() {
            icon = server
                .icon_base64
                .as_deref()
                .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).map(UniqueBytes::from).ok());
        }

        summaries.push(InstanceServerSummary {
            nbt_index: server.nbt_index,
            name: Arc::from(server.name),
            ip,
            hidden: server.hidden,
            accept_textures: server.accept_textures,
            png_icon: icon,
            pinging,
            status,
            ping,
        });
    }

    Ok(summaries)
}
