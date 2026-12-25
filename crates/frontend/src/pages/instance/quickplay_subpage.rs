use std::{ffi::OsString, path::Path, sync::Arc};

use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, InstanceServerSummary, InstanceStatus, InstanceWorldSummary},
    message::{BridgeDataLoadState, MessageToBackend, QuickPlayLaunch},
    serial::AtomicOptionSerial,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Colorize, Disableable, IndexPath, Sizable, Theme,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    list::{List, ListDelegate, ListItem, ListState},
    spinner::Spinner,
    v_flex,
};

use crate::{
    entity::{DataEntities, instance::InstanceEntry},
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    modals::{server_dialog, world_dialog},
    png_render_cache, root,
};

pub struct InstanceQuickplaySubpage {
    instance: Entity<InstanceEntry>,
    backend_handle: BackendHandle,
    worlds_state: BridgeDataLoadState,
    world_list: Entity<ListState<WorldsListDelegate>>,
    servers_state: BridgeDataLoadState,
    server_list: Entity<ListState<ServersListDelegate>>,
    worlds_serial: AtomicOptionSerial,
    servers_serial: AtomicOptionSerial,
}

impl InstanceQuickplaySubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        data: &DataEntities,
        mut window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let instance_entity = instance.clone();
        let instance = instance.read(cx);
        let instance_id = instance.id;
        let is_running = instance.status != InstanceStatus::NotRunning;
        let saves_folder: Arc<Path> = instance.dot_minecraft_folder.join("saves").into();

        let worlds_state = instance.worlds_state.clone();
        let servers_state = instance.servers_state.clone();

        let worlds = instance.worlds.read(cx).clone().map(|l| l.to_vec());
        let worlds_list_delegate = WorldsListDelegate {
            id: instance_id,
            name: instance.name.clone(),
            saves_folder,
            data: data.clone(),
            is_running,
            loaded: worlds.is_some(),
            worlds: worlds.clone().unwrap_or_default(),
            searched: worlds.unwrap_or_default(),
            search_query: String::new(),
        };

        let servers = instance.servers.read(cx).clone().map(|l| l.to_vec());
        let servers_list_delegate = ServersListDelegate {
            id: instance_id,
            name: instance.name.clone(),
            data: data.clone(),
            is_running,
            loaded: servers.is_some(),
            servers: servers.clone().unwrap_or_default(),
            searched: servers.unwrap_or_default(),
            search_query: String::new(),
        };

        let worlds = instance.worlds.clone();
        let servers = instance.servers.clone();

        let window2 = &mut window;
        let world_list = cx.new(move |cx| {
            cx.observe(&worlds, |list: &mut ListState<WorldsListDelegate>, worlds, cx| {
                let worlds = worlds.read(cx).clone().map(|l| l.to_vec());
                let delegate = list.delegate_mut();
                delegate.set_worlds(worlds);
                cx.notify();
            })
            .detach();

            ListState::new(worlds_list_delegate, window2, cx)
                .selectable(false)
                .searchable(true)
        });

        let server_list = cx.new(move |cx| {
            cx.observe(&servers, |list: &mut ListState<ServersListDelegate>, servers, cx| {
                let servers = servers.read(cx).clone().map(|l| l.to_vec());
                let delegate = list.delegate_mut();
                delegate.set_servers(servers);
                cx.notify();
            })
            .detach();

            ListState::new(servers_list_delegate, window, cx)
                .selectable(false)
                .searchable(true)
        });

        let world_list_for_status = world_list.clone();
        let server_list_for_status = server_list.clone();
        cx.observe(&instance_entity, move |_, instance, cx| {
            let entry = instance.read(cx);
            let running = entry.status != InstanceStatus::NotRunning;
            let saves_folder: Arc<Path> = entry.dot_minecraft_folder.join("saves").into();
            world_list_for_status.update(cx, |list, cx| {
                let delegate = list.delegate_mut();
                if delegate.is_running != running || delegate.saves_folder != saves_folder {
                    delegate.is_running = running;
                    delegate.saves_folder = saves_folder;
                    cx.notify();
                }
            });
            server_list_for_status.update(cx, |list, cx| {
                let delegate = list.delegate_mut();
                if delegate.is_running != running {
                    delegate.is_running = running;
                    cx.notify();
                }
            });
            cx.notify();
        })
        .detach();

        Self {
            instance: instance_entity,
            backend_handle: data.backend_handle.clone(),
            worlds_state,
            world_list,
            servers_state,
            server_list,
            worlds_serial: AtomicOptionSerial::default(),
            servers_serial: AtomicOptionSerial::default(),
        }
    }
}

impl Render for InstanceQuickplaySubpage {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let theme = cx.theme();
        let instance = self.instance.read(cx);
        let playtime = instance.playtime;
        let instance_id = instance.id;
        let is_running = instance.status != InstanceStatus::NotRunning;
        let saves_folder: Arc<Path> = instance.dot_minecraft_folder.join("saves").into();
        let worlds_count = instance.worlds.read(cx).as_ref().map(|w| w.len());
        let servers_count = instance.servers.read(cx).as_ref().map(|s| s.len());

        self.worlds_state.set_observed();
        if self.worlds_state.should_load() {
            self.backend_handle.send_with_serial(
                MessageToBackend::RequestLoadWorlds { id: instance_id },
                &self.worlds_serial,
            );
        }

        self.servers_state.set_observed();
        if self.servers_state.should_load() {
            self.backend_handle.send_with_serial(
                MessageToBackend::RequestLoadServers { id: instance_id },
                &self.servers_serial,
            );
        }

        let worlds_title: SharedString = match worlds_count {
            Some(n) => format!("{} ({n})", t::instance::worlds()).into(),
            None => t::instance::worlds().into(),
        };
        let servers_title: SharedString = match servers_count {
            Some(n) => format!("{} ({n})", t::instance::servers()).into(),
            None => t::instance::servers().into(),
        };

        let worlds_header = h_flex()
            .mb_1()
            .ml_1()
            .gap_2()
            .items_center()
            .justify_between()
            .child(div().text_lg().truncate().child(worlds_title))
            .child(
                h_flex()
                    .gap_1()
                    .flex_shrink_0()
                    .child(
                        Button::new("refresh_worlds")
                            .compact()
                            .small()
                            .ghost()
                            .icon(PandoraIcon::RefreshCcw)
                            .tooltip("Refresh worlds")
                            .on_click({
                                let backend = self.backend_handle.clone();
                                move |_, _, _| {
                                    backend.send(MessageToBackend::RefreshWorlds { id: instance_id });
                                }
                            }),
                    )
                    .child(
                        Button::new("open_saves_folder")
                            .compact()
                            .small()
                            .ghost()
                            .icon(PandoraIcon::FolderOpen)
                            .tooltip("Open saves folder")
                            .on_click({
                                let saves_folder = saves_folder.clone();
                                move |_, window, cx| {
                                    crate::open_folder(&saves_folder, window, cx);
                                }
                            }),
                    )
                    .child(
                        Button::new("import_world")
                            .compact()
                            .small()
                            .info()
                            .icon(PandoraIcon::Plus)
                            .label("Import")
                            .disabled(is_running)
                            .on_click({
                                let backend = self.backend_handle.clone();
                                move |_, window, cx| {
                                    world_dialog::open_import_world_dialog(
                                        instance_id,
                                        backend.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    ),
            );

        let servers_header = h_flex()
            .mb_1()
            .ml_1()
            .gap_2()
            .items_center()
            .justify_between()
            .child(div().text_lg().truncate().child(servers_title))
            .child(
                h_flex()
                    .gap_1()
                    .flex_shrink_0()
                    .child(
                        Button::new("refresh_servers")
                            .compact()
                            .small()
                            .ghost()
                            .icon(PandoraIcon::RefreshCcw)
                            .tooltip("Refresh and re-ping servers")
                            .on_click({
                                let backend = self.backend_handle.clone();
                                move |_, _, _| {
                                    backend.send(MessageToBackend::RefreshServers { id: instance_id });
                                }
                            }),
                    )
                    .child(
                        Button::new("add_server")
                            .compact()
                            .small()
                            .info()
                            .icon(PandoraIcon::Plus)
                            .label("Add")
                            .disabled(is_running)
                            .on_click({
                                let backend = self.backend_handle.clone();
                                move |_, window, cx| {
                                    server_dialog::open_add_server_dialog(
                                        instance_id,
                                        backend.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    ),
            );

        let total_playtime = format_playtime(playtime.total_secs);
        let current_session = if playtime.current_session_secs > 0 {
            format_playtime(playtime.current_session_secs)
        } else {
            t::instance::current_session::not_running().into()
        };

        v_flex()
            .p_4()
            .gap_4()
            .size_full()
            .min_w_0()
            .min_h_0()
            .when(is_running, |this| {
                this.child(
                    Alert::warning(
                        "running_warning",
                        "This instance is currently running. Editing servers or worlds is disabled because the game can overwrite changes.",
                    )
                    .icon(PandoraIcon::TriangleAlert),
                )
            })
            .child(
                h_flex()
                    .gap_4()
                    .flex_wrap()
                    .child(card(
                        t::instance::current_session(),
                        current_session.into(),
                        theme,
                        cx,
                    ))
                    .child(card(
                        t::instance::total_playtime(),
                        total_playtime,
                        theme,
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .gap_4()
                    .child(
                        v_flex().flex_1().min_w_0().h_full().child(worlds_header).child(
                            crate::theme_surfaces::style_card(
                                v_flex().text_base().flex_1().min_w_0().min_h_0(),
                                theme.radius,
                                cx,
                            )
                            .child(List::new(&self.world_list).search_placeholder(t::common::search())),
                        ),
                    )
                    .child(
                        v_flex().flex_1().min_w_0().h_full().child(servers_header).child(
                            crate::theme_surfaces::style_card(
                                v_flex().text_base().flex_1().min_w_0().min_h_0(),
                                theme.radius,
                                cx,
                            )
                            .child(List::new(&self.server_list).search_placeholder(t::common::search())),
                        ),
                    ),
            )
    }
}

fn card(label: impl Into<SharedString>, value: SharedString, theme: &Theme, cx: &App) -> Div {
    crate::theme_surfaces::style_card(
        v_flex()
            .gap_1()
            .px_3()
            .py_2()
            .min_w_40(),
        theme.radius,
        cx,
    )
    .child(div().text_sm().text_color(theme.muted_foreground).child(label.into()))
    .child(div().text_lg().child(value))
}

fn format_playtime(total_secs: u64) -> SharedString {
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;

    if hours > 0 {
        format!("{hours}{} {minutes}{}", t::time::h(), t::time::m()).into()
    } else if minutes > 0 {
        format!("{minutes}{} {seconds}{}", t::time::m(), t::time::s()).into()
    } else {
        format!("{seconds}{}", t::time::s()).into()
    }
}

fn format_bytes(bytes: u64) -> String {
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

pub struct WorldsListDelegate {
    id: InstanceID,
    name: SharedString,
    saves_folder: Arc<Path>,
    data: DataEntities,
    is_running: bool,
    loaded: bool,
    worlds: Vec<InstanceWorldSummary>,
    searched: Vec<InstanceWorldSummary>,
    search_query: String,
}

impl WorldsListDelegate {
    fn set_worlds(&mut self, worlds: Option<Vec<InstanceWorldSummary>>) {
        self.loaded = worlds.is_some();
        self.worlds = worlds.unwrap_or_default();
        self.searched = self.apply_search(&self.search_query);
    }

    fn apply_search(&self, query: &str) -> Vec<InstanceWorldSummary> {
        let trimmed = query.trim().to_lowercase();
        if trimmed.is_empty() {
            self.worlds.clone()
        } else {
            self.worlds
                .iter()
                .filter(|w| {
                    w.title.to_lowercase().contains(&trimmed)
                        || w.subtitle.to_lowercase().contains(&trimmed)
                        || w.relative_path.as_str().to_lowercase().contains(&trimmed)
                        || w.version
                            .as_deref()
                            .is_some_and(|v| v.to_lowercase().contains(&trimmed))
                        || w.game_mode
                            .as_deref()
                            .is_some_and(|g| g.to_lowercase().contains(&trimmed))
                })
                .cloned()
                .collect()
        }
    }
}

impl ListDelegate for WorldsListDelegate {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.searched.len()
    }

    fn loading(&self, _cx: &App) -> bool {
        !self.loaded
    }

    fn render_loading(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .h_1_2()
            .items_center()
            .justify_center()
            .child(Spinner::new().color(cx.theme().muted_foreground).with_size(px(36.0)))
    }

    fn render_empty(&mut self, _window: &mut Window, cx: &mut Context<ListState<Self>>) -> impl IntoElement {
        let message: SharedString = if self.search_query.trim().is_empty() {
            "No worlds found. Click Import to add a world folder or zip.".into()
        } else {
            "No worlds match your search.".into()
        };
        v_flex()
            .w_full()
            .py_8()
            .px_4()
            .items_center()
            .justify_center()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message),
            )
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let summary = self.searched.get(ix.row)?;
        let is_running = self.is_running;

        let icon = if let Some(png_icon) = summary.png_icon.as_ref() {
            png_render_cache::render(png_icon.clone(), cx)
        } else {
            gpui::img(ImageSource::Resource(Resource::Embedded("images/default_world.png".into())))
        };
        let theme = cx.theme();

        let mut meta_parts: Vec<String> = Vec::with_capacity(3);
        if let Some(mode) = summary.game_mode.as_deref() {
            meta_parts.push(mode.to_string());
        }
        if let Some(version) = summary.version.as_deref() {
            meta_parts.push(version.to_string());
        }
        match summary.folder_size_bytes {
            Some(bytes) => meta_parts.push(format_bytes(bytes)),
            None => meta_parts.push("Calculating size...".to_string()),
        }
        let meta_line: SharedString = meta_parts.join(" • ").into();

        let description = v_flex()
            .flex_1()
            .min_w_0()
            .overflow_x_hidden()
            .gap_0p5()
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(SharedString::from(summary.title.clone())),
            )
            .child(
                div()
                    .truncate()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(summary.subtitle.clone())),
            )
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(meta_line),
            );

        let id = self.id;
        let name = self.name.clone();
        let data = self.data.clone();
        let target = summary.relative_path.file_name().unwrap_or_default().to_owned();
        let world_path: Arc<Path> = summary.path(&self.saves_folder).into();
        let rel_for_rename = summary.relative_path.clone();
        let rel_for_delete = summary.relative_path.clone();
        let world_title: SharedString = summary.title.clone().into();
        let folder_name: SharedString = summary
            .relative_path
            .file_name()
            .unwrap_or_default()
            .to_string()
            .into();

        let backend_rename = data.backend_handle.clone();
        let backend_delete = data.backend_handle.clone();
        let row_index = ix.row;

        let (row_bg, row_border) = crate::theme_surfaces::card_row_colors(cx);
        let disabled_icon_fg = crate::theme_surfaces::disabled_icon_color(cx);
        let row_radius = theme.radius;
        let actions = h_flex()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new(("world-open", row_index))
                    .compact()
                    .small()
                    .ghost()
                    .icon(PandoraIcon::FolderOpen)
                    .tooltip("Open world folder")
                    .on_click(move |_, window, cx| {
                        crate::open_folder(&world_path, window, cx);
                    }),
            )
            .child(
                Button::new(("world-rename", row_index))
                    .compact()
                    .small()
                    .ghost()
                    .icon(PandoraIcon::Type)
                    .tooltip("Rename world")
                    .disabled(is_running)
                    .when(is_running, |b| b.text_color(disabled_icon_fg))
                    .on_click({
                        let world_title = world_title.clone();
                        move |_, window, cx| {
                            world_dialog::open_rename_world_dialog(
                                id,
                                rel_for_rename.clone(),
                                world_title.clone(),
                                backend_rename.clone(),
                                window,
                                cx,
                            );
                        }
                    }),
            )
            .child(
                Button::new(("world-delete", row_index))
                    .compact()
                    .small()
                    .danger()
                    .ghost()
                    .icon(PandoraIcon::Trash2)
                    .tooltip("Delete world")
                    .disabled(is_running)
                    .when(is_running, |b| b.text_color(disabled_icon_fg))
                    .on_click(move |_, window, cx| {
                        world_dialog::open_delete_world_dialog(
                            id,
                            rel_for_delete.clone(),
                            world_title.clone(),
                            folder_name.clone(),
                            backend_delete.clone(),
                            window,
                            cx,
                        );
                    }),
            );

        let item = ListItem::new(ix).px_2().py_1().child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_3()
                .px_3()
                .py_2p5()
                .items_center()
                .rounded(row_radius)
                .bg(row_bg)
                .border_1()
                .border_color(row_border)
                .child(
                    Button::new(("world-play", row_index))
                        .success()
                        .icon(PandoraIcon::Play)
                        .flex_shrink_0()
                        .on_click(move |_, window, cx| {
                            root::start_instance(
                                id,
                                name.clone(),
                                Some(QuickPlayLaunch::Singleplayer(target.clone().into())),
                                &data,
                                window,
                                cx,
                            );
                        }),
                )
                .child(icon.size_12().min_w_12().min_h_12().rounded(row_radius).flex_shrink_0())
                .child(description)
                .child(actions),
        );

        Some(item)
    }

    fn set_selected_index(
        &mut self,
        _ix: Option<IndexPath>,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) {
    }

    fn perform_search(
        &mut self,
        query: &str,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        self.search_query = query.to_string();
        self.searched = self.apply_search(query);
        Task::ready(())
    }
}

pub struct ServersListDelegate {
    id: InstanceID,
    name: SharedString,
    data: DataEntities,
    is_running: bool,
    loaded: bool,
    servers: Vec<InstanceServerSummary>,
    searched: Vec<InstanceServerSummary>,
    search_query: String,
}

impl ListDelegate for ServersListDelegate {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.searched.len()
    }

    fn loading(&self, _cx: &App) -> bool {
        !self.loaded
    }

    fn render_loading(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .h_1_2()
            .items_center()
            .justify_center()
            .child(Spinner::new().color(cx.theme().muted_foreground).with_size(px(36.0)))
    }

    fn render_empty(&mut self, _window: &mut Window, cx: &mut Context<ListState<Self>>) -> impl IntoElement {
        let message: SharedString = if self.search_query.trim().is_empty() {
            "No servers yet. Click Add to add a server.".into()
        } else {
            "No servers match your search.".into()
        };
        v_flex()
            .w_full()
            .py_8()
            .px_4()
            .items_center()
            .justify_center()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message),
            )
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let interface_config = InterfaceConfig::get(cx);
        let hide_server_addresses = interface_config.hide_server_addresses;

        let summary = self.searched.get(ix.row)?;
        let can_reorder = self.can_reorder();
        let is_running = self.is_running;

        let icon = if let Some(png_icon) = summary.png_icon.as_ref() {
            png_render_cache::render(png_icon.clone(), cx)
        } else {
            gpui::img(ImageSource::Resource(Resource::Embedded("images/default_world.png".into())))
        };

        let ip_text: SharedString = if hide_server_addresses {
            "".into()
        } else {
            format!("({})", summary.ip).into()
        };
        let (row_bg, row_border) = crate::theme_surfaces::card_row_colors(cx);
        let disabled_icon_fg = crate::theme_surfaces::disabled_icon_color(cx);
        let theme = cx.theme();
        let row_radius = theme.radius;
        let motd_shadow_color = if theme.is_dark() {
            gpui::hsla(0.0, 0.0, 0.0, 0.75)
        } else {
            gpui::hsla(0.0, 0.0, 0.0, 0.45)
        };
        let description = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .justify_center()
            .gap_1()
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .line_height(rems(1.25))
                    .child(
                        div()
                            .min_w_0()
                            .flex_shrink(1.0)
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(SharedString::from(summary.name.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(ip_text),
                    )
                    .when(summary.hidden, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .px_1()
                                .rounded(theme.radius)
                                .border_1()
                                .border_color(theme.border)
                                .text_color(theme.muted_foreground)
                                .flex_shrink_0()
                                .child("hidden"),
                        )
                    })
                    .when_some(summary.status.as_ref(), |this, status| {
                        if let Some(players) = &status.players {
                            this.child(
                                div()
                                    .flex_shrink_0()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{}/{}", players.online, players.max)),
                            )
                        } else {
                            this.child(
                                div()
                                    .flex_shrink_0()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("???"),
                            )
                        }
                    })
                    .when_some(summary.ping.as_ref(), |this, ping| {
                        let millis = ping.as_millis();
                        let color = if millis < 25 {
                            theme.success
                        } else if millis < 175 {
                            theme.warning.mix_oklab(theme.success, (millis - 25) as f32 / 150.0)
                        } else if millis < 575 {
                            theme.danger.mix_oklab(theme.warning, (millis - 175) as f32 / 400.0)
                        } else {
                            theme.danger
                        };

                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_sm()
                                .text_color(color)
                                .child(format!("{millis}ms")),
                        )
                    })
                    .when(summary.status.is_none() && summary.pinging, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t::instance::quickplay::pinging()),
                        )
                    }),
            )
            .when_some(summary.status.as_ref(), |this, status| {
                let shadow_text = create_motd_shadow_text(&status.description, motd_shadow_color);
                this.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_0p5()
                        .overflow_hidden()
                        .child(
                            div()
                                .relative()
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .line_clamp(2)
                                .text_ellipsis()
                                .text_lg()
                                .line_height(rems(1.4))
                                .max_h(rems(2.8))
                                .font_family("Minecraft Default")
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(1.0))
                                        .left(px(1.0))
                                        .right(px(-1.0))
                                        .overflow_hidden()
                                        .line_clamp(2)
                                        .text_ellipsis()
                                        .text_lg()
                                        .line_height(rems(1.4))
                                        .max_h(rems(2.8))
                                        .font_family("Minecraft Default")
                                        .text_color(motd_shadow_color)
                                        .child(shadow_text),
                                )
                                .child(
                                    div()
                                        .relative()
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .line_clamp(2)
                                        .text_ellipsis()
                                        .text_lg()
                                        .line_height(rems(1.4))
                                        .max_h(rems(2.8))
                                        .font_family("Minecraft Default")
                                        .child(crate::component::create_styled_text(&status.description, false)),
                                ),
                        )
                        .when_some(status.version.as_ref(), |this, version| {
                            this.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .line_height(rems(1.15))
                                    .text_color(theme.muted_foreground)
                                    .child(SharedString::from(version.name.clone())),
                            )
                        }),
                )
            })
            .when(summary.status.is_none() && !summary.pinging && !summary.hidden, |this| {
                this.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .line_height(rems(1.25))
                        .text_color(theme.danger)
                        .child(t::instance::quickplay::unable_to_get_status()),
                )
            });

        let id = self.id;
        let name = self.name.clone();
        let data = self.data.clone();
        let target = OsString::from(summary.ip.to_string());
        let row_index = ix.row;
        let server_for_edit = summary.clone();
        let nbt_index = summary.nbt_index;
        let server_name_for_delete: SharedString = summary.name.clone().into();
        let server_ip_for_delete: SharedString = summary.ip.clone().into();
        let backend_edit = data.backend_handle.clone();
        let backend_delete = data.backend_handle.clone();

        let move_up_disabled = !can_reorder || is_running || row_index == 0;
        let move_up = Button::new(("server-up", row_index))
            .compact()
            .small()
            .ghost()
            .icon(PandoraIcon::ArrowUp)
            .tooltip("Move up")
            .disabled(move_up_disabled)
            .when(move_up_disabled, |b| b.text_color(disabled_icon_fg))
            .on_click(cx.listener(move |this, _, _, cx| {
                let delegate = this.delegate_mut();
                if !delegate.can_reorder() || delegate.is_running || row_index == 0 {
                    return;
                }
                let from_nbt = delegate.searched[row_index].nbt_index;
                let to_nbt = delegate.searched[row_index - 1].nbt_index;
                delegate.reorder_servers(from_nbt, to_nbt, cx);
            }));

        let move_down_disabled = !can_reorder || is_running || row_index + 1 >= self.searched.len();
        let move_down = Button::new(("server-down", row_index))
            .compact()
            .small()
            .ghost()
            .icon(PandoraIcon::ArrowDown)
            .tooltip("Move down")
            .disabled(move_down_disabled)
            .when(move_down_disabled, |b| b.text_color(disabled_icon_fg))
            .on_click(cx.listener(move |this, _, _, cx| {
                let delegate = this.delegate_mut();
                if !delegate.can_reorder() || delegate.is_running || row_index + 1 >= delegate.searched.len() {
                    return;
                }
                let from_nbt = delegate.searched[row_index].nbt_index;
                let to_nbt = delegate.searched[row_index + 1].nbt_index;
                delegate.reorder_servers(from_nbt, to_nbt, cx);
            }));

        let edit_btn = Button::new(("server-edit", row_index))
            .compact()
            .small()
            .ghost()
            .icon(PandoraIcon::Settings)
            .tooltip("Edit server")
            .disabled(is_running)
            .when(is_running, |b| b.text_color(disabled_icon_fg))
            .on_click(move |_, window, cx| {
                server_dialog::open_edit_server_dialog(
                    id,
                    server_for_edit.clone(),
                    backend_edit.clone(),
                    window,
                    cx,
                );
            });

        let delete_btn = Button::new(("server-delete", row_index))
            .compact()
            .small()
            .danger()
            .ghost()
            .icon(PandoraIcon::Trash2)
            .tooltip("Delete server")
            .disabled(is_running)
            .when(is_running, |b| b.text_color(disabled_icon_fg))
            .on_click(move |_, window, cx| {
                server_dialog::open_delete_server_dialog(
                    id,
                    nbt_index,
                    server_name_for_delete.clone(),
                    server_ip_for_delete.clone(),
                    backend_delete.clone(),
                    window,
                    cx,
                );
            });

        let item = ListItem::new(ix).px_2().py_1().child(
            h_flex()
                .w_full()
                .min_w_0()
                .h(px(108.0))
                .gap_3()
                .px_3()
                .py_2()
                .items_center()
                .overflow_hidden()
                .rounded(row_radius)
                .bg(row_bg)
                .border_1()
                .border_color(row_border)
                .child(
                    Button::new(("server-play", row_index))
                        .success()
                        .icon(PandoraIcon::Play)
                        .flex_shrink_0()
                        .on_click(move |_, window, cx| {
                            root::start_instance(
                                id,
                                name.clone(),
                                Some(QuickPlayLaunch::Multiplayer(target.clone())),
                                &data,
                                window,
                                cx,
                            );
                        }),
                )
                .child(icon.size_12().min_w_12().min_h_12().rounded(row_radius).flex_shrink_0())
                .child(description)
                .child(
                    h_flex()
                        .gap_1()
                        .flex_shrink_0()
                        .items_center()
                        .child(v_flex().gap_0p5().child(move_up).child(move_down))
                        .child(edit_btn)
                        .child(delete_btn),
                ),
        );

        Some(item)
    }

    fn set_selected_index(
        &mut self,
        _ix: Option<IndexPath>,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) {
    }

    fn perform_search(
        &mut self,
        query: &str,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        self.search_query = query.to_string();
        self.searched = self.apply_search(query);
        Task::ready(())
    }
}

impl ServersListDelegate {
    fn can_reorder(&self) -> bool {
        self.search_query.trim().is_empty()
    }

    fn set_servers(&mut self, servers: Option<Vec<InstanceServerSummary>>) {
        self.loaded = servers.is_some();
        self.servers = servers.unwrap_or_default();
        self.searched = self.apply_search(&self.search_query);
    }

    fn apply_search(&self, query: &str) -> Vec<InstanceServerSummary> {
        let trimmed = query.trim().to_lowercase();
        if trimmed.is_empty() {
            self.servers.clone()
        } else {
            self.servers
                .iter()
                .filter(|s| {
                    s.name.to_lowercase().contains(&trimmed)
                        || s.ip.to_lowercase().contains(&trimmed)
                })
                .cloned()
                .collect()
        }
    }

    fn reorder_servers(
        &mut self,
        from_index: usize,
        to_index: usize,
        cx: &mut Context<ListState<Self>>,
    ) {
        if !self.can_reorder() || self.is_running {
            return;
        }

        self.data.backend_handle.send(MessageToBackend::ReorderServers {
            id: self.id,
            from_index,
            to_index,
        });
        cx.notify();
    }
}

fn create_motd_shadow_text(
    text: &schema::text_component::FlatTextComponent,
    shadow_color: Hsla,
) -> gpui::StyledText {
    gpui::StyledText::new(&text.content).with_highlights(text.runs.iter().map(|run| {
        (
            run.range.clone(),
            gpui::HighlightStyle {
                color: Some(shadow_color),
                font_weight: run.style.bold.map(|bold| {
                    if bold {
                        gpui::FontWeight::BOLD
                    } else {
                        gpui::FontWeight::NORMAL
                    }
                }),
                font_style: run.style.italic.map(|italic| {
                    if italic {
                        gpui::FontStyle::Normal
                    } else {
                        gpui::FontStyle::Italic
                    }
                }),
                background_color: None,
                underline: run.style.underlined.map(|underline| {
                    if underline {
                        gpui::UnderlineStyle::default()
                    } else {
                        gpui::UnderlineStyle {
                            thickness: gpui::px(1.0),
                            ..Default::default()
                        }
                    }
                }),
                strikethrough: run.style.strikethrough.map(|strikethrough| {
                    if strikethrough {
                        gpui::StrikethroughStyle::default()
                    } else {
                        gpui::StrikethroughStyle {
                            thickness: gpui::px(1.0),
                            ..Default::default()
                        }
                    }
                }),
                fade_out: None,
            },
        )
    }))
}
