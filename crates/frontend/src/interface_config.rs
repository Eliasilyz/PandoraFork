use std::{cmp::Ordering, io::Write, path::Path, sync::Arc, time::Duration};

use bridge::instance::InstanceContentSummary;
use gpui::{App, BorrowAppContext, SharedString, Task};
use rand::RngCore;
use rustc_hash::FxHashSet;
use schema::{curseforge::CurseforgeClassId, modrinth::ModrinthProjectType, quickplay::QuickplayPreset};
use serde::{Deserialize, Serialize};

use crate::{component::named_dropdown::DropdownName, pages::instance::instance_page::InstanceSubpageType, ui::PageType};

struct InterfaceConfigHolder {
    config: InterfaceConfig,
    write_task: Option<Task<()>>,
    path: Arc<Path>,
}

impl gpui::Global for InterfaceConfigHolder {}

#[derive(Debug, Serialize, Deserialize)]
pub struct InterfaceConfig {
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub language: t::Language,

    // Theme
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub active_theme: Option<SharedString>,
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub font_family: Option<SharedString>,
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub font_size: Option<i32>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub background: CustomBackgroundConfig,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub surfaces: SurfaceCustomizationConfig,

    // Window state
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub main_window_bounds: WindowBounds,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub main_page: PageType,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub page_path: Arc<[PageType]>,

    // Sidebar options
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub sidebar_width: f32,
    #[serde(default = "schema::default_true", deserialize_with = "schema::try_deserialize")]
    pub show_sidebar_icons: bool,
    #[serde(default = "schema::default_true", deserialize_with = "schema::try_deserialize")]
    pub show_quickplay_page: bool,
    #[serde(default = "schema::default_true", deserialize_with = "schema::try_deserialize")]
    pub show_sidebar_recent_instances: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub show_sidebar_instances: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub sidebar_instances_mode: SidebarInstancesMode,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub favorite_instances: FxHashSet<SharedString>,

    // Instance management
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub quick_delete_mods: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub quick_delete_instance: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub preferred_add_content_source: PreferredAddContentSource,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_mods_sort_key: InstanceContentSortKey,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_mods_sort_enabled_first: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_resourcepacks_sort_key: InstanceContentSortKey,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_resourcepacks_sort_enabled_first: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_shaders_sort_key: InstanceContentSortKey,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_shaders_sort_enabled_first: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub show_snapshots_in_create_instance: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instances_view_mode: InstancesViewMode,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_group_order: Vec<Arc<str>>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_groups_closed: FxHashSet<SharedString>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_subpage: InstanceSubpageType,

    // Content
    #[serde(default = "schema::default_true", deserialize_with = "schema::try_deserialize")]
    pub content_install_latest: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub content_filter_version: bool,
    #[serde(default = "default_modrinth_project_type", deserialize_with = "schema::try_deserialize")]
    pub modrinth_page_project_type: ModrinthProjectType,
    #[serde(default = "default_curseforge_class_id", deserialize_with = "schema::try_deserialize")]
    pub curseforge_page_class_id: CurseforgeClassId,

    // Window options
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub hide_main_window_on_launch: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub live_game_output_display: LiveGameOutputDisplay,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub quit_on_main_closed: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub use_os_titlebar: bool,

    // Privacy options
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub hide_usernames: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub hide_skins: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub hide_server_addresses: bool,

    // Skins page
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub collapse_capes_in_skins_page: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub skin_list_sort_desc: bool,
    #[serde(default = "schema::default_true", deserialize_with = "schema::try_deserialize")]
    pub skin_list_show_3d: bool,
    #[serde(default = "default_zoom", deserialize_with = "schema::try_deserialize")]
    pub player_model_zoom: i32,

    // Quickplay
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub quickplay_preset: QuickplayPreset,
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub quickplay_minecraft_version: Option<SharedString>,
}

pub const DEFAULT_THEME: &'static str = "Default Dark";

#[cfg(windows)]
pub const DEFAULT_FONT: &'static str = "Inter 24pt 24pt";
#[cfg(not(windows))]
pub const DEFAULT_FONT: &'static str = "Inter 24pt";

pub const DEFAULT_FONT_SIZE: i32 = 16;

impl InterfaceConfig {
    pub fn set_active_theme(&mut self, theme: SharedString) {
        if theme == DEFAULT_THEME {
            self.active_theme = None;
        } else {
            self.active_theme = Some(theme);
        }
    }

    pub fn set_font_family(&mut self, font_family: SharedString) {
        if font_family == DEFAULT_FONT {
            self.font_family = None;
        } else {
            self.font_family = Some(font_family);
        }
    }

    pub fn set_font_size(&mut self, font_size: i32) {
        if font_size == DEFAULT_FONT_SIZE {
            self.font_size = None;
        } else {
            self.font_size = Some(font_size);
        }
    }

    pub fn apply_theme(cx: &mut App, log: bool) {
        cx.update_global::<InterfaceConfigHolder, _>(|holder, cx| {
            holder.config.background.clamp_in_place();
            holder.config.surfaces.clamp_in_place();

            let registry = gpui_component::ThemeRegistry::global(cx);
            let theme_config = if let Some(active_theme) = &holder.config.active_theme {
                if let Some(theme_config) = registry.themes().get(active_theme).cloned() {
                    theme_config
                } else {
                    if log {
                        log::warn!("Unable to find theme with name {}, using default theme", active_theme);
                    }
                    registry.default_dark_theme().clone()
                }
            } else {
                registry.default_dark_theme().clone()
            };

            let theme = gpui_component::Theme::global_mut(cx);

            theme.apply_config(&theme_config);

            theme.font_family = holder.config.font_family.clone().unwrap_or(SharedString::new_static(DEFAULT_FONT));
            theme.font_size = gpui::px(holder.config.font_size.unwrap_or(DEFAULT_FONT_SIZE).clamp(8, 32) as f32);
            theme.scrollbar_mode = gpui_component::scroll::ScrollbarMode::Always;

            let surface_theme = crate::theme_surfaces::apply_to_theme(&holder.config, theme);
            cx.set_global(surface_theme);
        });
        gpui_component::Theme::sync_base(cx);
        crate::background::on_theme_or_config_updated(cx);
        cx.refresh_windows();
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, strum::EnumIter)]
#[serde(rename_all = "lowercase")]
pub enum BackgroundFitMode {
    #[default]
    Cover,
    Contain,
    Stretch,
    Center,
}

impl BackgroundFitMode {
    pub fn name(self) -> DropdownName {
        match self {
            BackgroundFitMode::Cover => DropdownName::translated(t::settings::appearance::background::fit_cover),
            BackgroundFitMode::Contain => DropdownName::translated(t::settings::appearance::background::fit_contain),
            BackgroundFitMode::Stretch => DropdownName::translated(t::settings::appearance::background::fit_stretch),
            BackgroundFitMode::Center => DropdownName::translated(t::settings::appearance::background::fit_center),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CustomBackgroundConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default)]
    pub fit_mode: BackgroundFitMode,
    #[serde(default = "default_half")]
    pub position_x: f32,
    #[serde(default = "default_half")]
    pub position_y: f32,
    #[serde(default = "default_one")]
    pub opacity: f32,
    #[serde(default)]
    pub blur: f32,
    #[serde(default)]
    pub dim_color: u32,
    #[serde(default = "default_dim_strength")]
    pub dim_strength: f32,
    #[serde(default = "default_one")]
    pub video_speed: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ffmpeg_path: Option<String>,
}

fn default_half() -> f32 {
    0.5
}

fn default_one() -> f32 {
    1.0
}

fn default_dim_strength() -> f32 {
    0.35
}

impl Default for CustomBackgroundConfig {
    fn default() -> Self {
        Self {
            file_name: None,
            fit_mode: BackgroundFitMode::Cover,
            position_x: 0.5,
            position_y: 0.5,
            opacity: 1.0,
            blur: 0.0,
            dim_color: 0x000000,
            dim_strength: 0.35,
            video_speed: 1.0,
            ffmpeg_path: None,
        }
    }
}

impl CustomBackgroundConfig {
    pub fn clamp_in_place(&mut self) {
        self.position_x = self.position_x.clamp(0.0, 1.0);
        self.position_y = self.position_y.clamp(0.0, 1.0);
        self.opacity = self.opacity.clamp(0.05, 1.0);
        self.blur = self.blur.clamp(0.0, 40.0);
        self.dim_color &= 0x00FF_FFFF;
        self.dim_strength = self.dim_strength.clamp(0.0, 0.90);
        self.video_speed = self.video_speed.clamp(0.25, 2.0);
        if let Some(path) = &mut self.ffmpeg_path {
            let trimmed = path.trim().to_string();
            if trimmed.is_empty() {
                self.ffmpeg_path = None;
            } else {
                *path = trimmed;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, strum::EnumIter)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceKind {
    #[default]
    Cards,
    Sidebar,
    TopBar,
    Modals,
    Dropdowns,
    Inputs,
}

impl SurfaceKind {
    pub fn name(self) -> DropdownName {
        match self {
            SurfaceKind::Cards => DropdownName::translated(t::settings::appearance::surfaces::cards),
            SurfaceKind::Sidebar => DropdownName::translated(t::settings::appearance::surfaces::sidebar),
            SurfaceKind::TopBar => DropdownName::translated(t::settings::appearance::surfaces::top_bar),
            SurfaceKind::Modals => DropdownName::translated(t::settings::appearance::surfaces::modals),
            SurfaceKind::Dropdowns => DropdownName::translated(t::settings::appearance::surfaces::dropdowns),
            SurfaceKind::Inputs => DropdownName::translated(t::settings::appearance::surfaces::inputs),
        }
    }

    pub fn min_opacity(self) -> f32 {
        match self {
            SurfaceKind::Cards => 0.0,
            SurfaceKind::Sidebar => 0.25,
            SurfaceKind::TopBar => 0.0,
            SurfaceKind::Modals => 0.55,
            SurfaceKind::Dropdowns => 0.60,
            SurfaceKind::Inputs => 0.35,
        }
    }

    pub fn default_style(self) -> SurfaceStyleConfig {
        let opacity = match self {
            SurfaceKind::Cards => 0.72,
            SurfaceKind::Sidebar => 0.85,
            SurfaceKind::TopBar => 0.75,
            SurfaceKind::Modals => 0.94,
            SurfaceKind::Dropdowns => 0.95,
            SurfaceKind::Inputs => 0.85,
        };
        SurfaceStyleConfig {
            color: None,
            opacity,
            blur: 0.0,
            show_border: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SurfaceStyleConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
    #[serde(default = "default_one")]
    pub opacity: f32,
    #[serde(default)]
    pub blur: f32,
    #[serde(default = "schema::default_true")]
    pub show_border: bool,
}

impl Default for SurfaceStyleConfig {
    fn default() -> Self {
        SurfaceKind::Cards.default_style()
    }
}

impl SurfaceStyleConfig {
    pub fn clamp_for(&mut self, kind: SurfaceKind) {
        if let Some(color) = &mut self.color {
            *color &= 0x00FF_FFFF;
        }
        self.opacity = self.opacity.clamp(kind.min_opacity(), 1.0);
        self.blur = self.blur.clamp(0.0, 30.0);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SurfaceCustomizationConfig {
    #[serde(default = "default_cards_style")]
    pub cards: SurfaceStyleConfig,
    #[serde(default = "default_sidebar_style")]
    pub sidebar: SurfaceStyleConfig,
    #[serde(default = "default_topbar_style")]
    pub top_bar: SurfaceStyleConfig,
    #[serde(default = "default_modals_style")]
    pub modals: SurfaceStyleConfig,
    #[serde(default = "default_dropdowns_style")]
    pub dropdowns: SurfaceStyleConfig,
    #[serde(default = "default_inputs_style")]
    pub inputs: SurfaceStyleConfig,
}

fn default_cards_style() -> SurfaceStyleConfig {
    SurfaceKind::Cards.default_style()
}
fn default_sidebar_style() -> SurfaceStyleConfig {
    SurfaceKind::Sidebar.default_style()
}
fn default_topbar_style() -> SurfaceStyleConfig {
    SurfaceKind::TopBar.default_style()
}
fn default_modals_style() -> SurfaceStyleConfig {
    SurfaceKind::Modals.default_style()
}
fn default_dropdowns_style() -> SurfaceStyleConfig {
    SurfaceKind::Dropdowns.default_style()
}
fn default_inputs_style() -> SurfaceStyleConfig {
    SurfaceKind::Inputs.default_style()
}

impl Default for SurfaceCustomizationConfig {
    fn default() -> Self {
        Self {
            cards: default_cards_style(),
            sidebar: default_sidebar_style(),
            top_bar: default_topbar_style(),
            modals: default_modals_style(),
            dropdowns: default_dropdowns_style(),
            inputs: default_inputs_style(),
        }
    }
}

impl SurfaceCustomizationConfig {
    pub fn clamp_in_place(&mut self) {
        self.cards.clamp_for(SurfaceKind::Cards);
        self.sidebar.clamp_for(SurfaceKind::Sidebar);
        self.top_bar.clamp_for(SurfaceKind::TopBar);
        self.modals.clamp_for(SurfaceKind::Modals);
        self.dropdowns.clamp_for(SurfaceKind::Dropdowns);
        self.inputs.clamp_for(SurfaceKind::Inputs);
    }

    pub fn get(&self, kind: SurfaceKind) -> &SurfaceStyleConfig {
        match kind {
            SurfaceKind::Cards => &self.cards,
            SurfaceKind::Sidebar => &self.sidebar,
            SurfaceKind::TopBar => &self.top_bar,
            SurfaceKind::Modals => &self.modals,
            SurfaceKind::Dropdowns => &self.dropdowns,
            SurfaceKind::Inputs => &self.inputs,
        }
    }

    pub fn get_mut(&mut self, kind: SurfaceKind) -> &mut SurfaceStyleConfig {
        match kind {
            SurfaceKind::Cards => &mut self.cards,
            SurfaceKind::Sidebar => &mut self.sidebar,
            SurfaceKind::TopBar => &mut self.top_bar,
            SurfaceKind::Modals => &mut self.modals,
            SurfaceKind::Dropdowns => &mut self.dropdowns,
            SurfaceKind::Inputs => &mut self.inputs,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, strum::EnumIter)]
#[serde(rename_all = "lowercase")]
pub enum LiveGameOutputDisplay {
    #[default]
    TabOnInstancePage,
    SeparateWindow,
    Hidden,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, strum::EnumIter)]
#[serde(rename_all = "lowercase")]
pub enum InstanceContentSortKey {
    #[default]
    Name,
    ModId,
    Filename,
    ModifiedTime,
    FileSize,
}

impl InstanceContentSortKey {
    pub fn name(self) -> DropdownName {
        match self {
            InstanceContentSortKey::Name => DropdownName::translated(t::instance::content::sort_key::name),
            InstanceContentSortKey::ModId => DropdownName::translated(t::instance::content::sort_key::mod_id),
            InstanceContentSortKey::Filename => DropdownName::translated(t::instance::content::sort_key::filename),
            InstanceContentSortKey::ModifiedTime => DropdownName::translated(t::instance::content::sort_key::modified_time),
            InstanceContentSortKey::FileSize => DropdownName::translated(t::instance::content::sort_key::filesize),
        }
    }

    pub fn compare(self, a: &InstanceContentSummary, b: &InstanceContentSummary) -> Ordering {
        match self {
            InstanceContentSortKey::Name => {
                let name_a = a.content_summary.name.as_deref().or(a.content_summary.id.as_deref()).unwrap_or(&*a.filename);
                let name_b = b.content_summary.name.as_deref().or(b.content_summary.id.as_deref()).unwrap_or(&*b.filename);
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::ModId => {
                let name_a = a.content_summary.id.as_deref().or(a.content_summary.name.as_deref()).unwrap_or(&*a.filename);
                let name_b = b.content_summary.id.as_deref().or(b.content_summary.name.as_deref()).unwrap_or(&*b.filename);
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::Filename => {
                let name_a = &*a.filename;
                let name_b = &*b.filename;
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::ModifiedTime => {
                a.modified_unix_ms.cmp(&b.modified_unix_ms).reverse()
            },
            InstanceContentSortKey::FileSize => {
                a.content_summary.filesize.unwrap_or(0).cmp(&b.content_summary.filesize.unwrap_or(0)).reverse()
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum PreferredAddContentSource {
    #[default]
    Modrinth,
    CurseForge,
    File,
}

fn default_zoom() -> i32 {
    100
}

fn default_modrinth_project_type() -> ModrinthProjectType {
    ModrinthProjectType::Mod
}

fn default_curseforge_class_id() -> CurseforgeClassId {
    CurseforgeClassId::Mod
}

impl Default for InterfaceConfig {
    fn default() -> Self {
        Self {
            language: Default::default(),
            active_theme: Default::default(),
            font_family: None,
            font_size: None,
            background: Default::default(),
            surfaces: Default::default(),
            main_window_bounds: Default::default(),
            main_page: Default::default(),
            page_path: Default::default(),
            sidebar_width: Default::default(),
            show_sidebar_icons: true,
            show_quickplay_page: true,
            show_sidebar_recent_instances: true,
            show_sidebar_instances: false,
            sidebar_instances_mode: SidebarInstancesMode::default(),
            favorite_instances: Default::default(),
            quick_delete_mods: Default::default(),
            quick_delete_instance: Default::default(),
            preferred_add_content_source: Default::default(),
            instance_mods_sort_key: Default::default(),
            instance_mods_sort_enabled_first: Default::default(),
            instance_resourcepacks_sort_key: Default::default(),
            instance_resourcepacks_sort_enabled_first: Default::default(),
            instance_shaders_sort_key: Default::default(),
            instance_shaders_sort_enabled_first: Default::default(),
            content_install_latest: true,
            content_filter_version: Default::default(),
            modrinth_page_project_type: default_modrinth_project_type(),
            curseforge_page_class_id: default_curseforge_class_id(),
            hide_main_window_on_launch: false,
            live_game_output_display: LiveGameOutputDisplay::default(),
            quit_on_main_closed: false,
            use_os_titlebar: false,
            hide_server_addresses: false,
            hide_usernames: false,
            hide_skins: false,
            show_snapshots_in_create_instance: Default::default(),
            instances_view_mode: Default::default(),
            instance_group_order: Vec::new(),
            instance_groups_closed: Default::default(),
            instance_subpage: Default::default(),
            collapse_capes_in_skins_page: false,
            skin_list_sort_desc: false,
            skin_list_show_3d: true,
            player_model_zoom: default_zoom(),
            quickplay_preset: QuickplayPreset::Vanilla,
            quickplay_minecraft_version: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, strum::EnumIter)]
#[serde(rename_all = "snake_case")]
pub enum SidebarInstancesMode {
    #[default]
    All,
    FavoritesOnly,
}

impl SidebarInstancesMode {
    pub fn name(self) -> DropdownName {
        match self {
            SidebarInstancesMode::All => DropdownName::translated(t::settings::appearance::sidebar::instances_mode_all),
            SidebarInstancesMode::FavoritesOnly => DropdownName::translated(t::settings::appearance::sidebar::instances_mode_favorites),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum WindowBounds {
    #[default]
    Inherit,
    Windowed {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    Maximized {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    Fullscreen {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, strum::EnumIter)]
#[serde(rename_all = "lowercase")]
pub enum InstancesViewMode {
    #[default]
    Cards,
    List,
}

impl InstancesViewMode {
    pub fn name(self) -> DropdownName {
        match self {
            InstancesViewMode::Cards => DropdownName::translated(t::common::layout::cards),
            InstancesViewMode::List => DropdownName::translated(t::common::layout::list),
        }
    }
}

impl InterfaceConfig {
    pub fn init(cx: &mut App, path: Arc<Path>) {
        cx.set_global(InterfaceConfigHolder {
            config: try_read_json(&path),
            write_task: None,
            path,
        });
    }

    pub fn get(cx: &App) -> &Self {
        &cx.global::<InterfaceConfigHolder>().config
    }

    pub fn force_save(cx: &mut App) {
        cx.global_mut::<InterfaceConfigHolder>().write_to_disk();
    }

    pub fn get_mut(cx: &mut App) -> &mut Self {
        if cx.global::<InterfaceConfigHolder>().write_task.is_none() {
            let task = cx.spawn(async |app| {
                app.background_executor().timer(Duration::from_secs(5)).await;
                _ = app.update_global::<InterfaceConfigHolder, _>(|holder, _| {
                    holder.write_to_disk();
                });
            });

            let holder = cx.global_mut::<InterfaceConfigHolder>();
            holder.write_task = Some(task);
            &mut holder.config
        } else {
            &mut cx.global_mut::<InterfaceConfigHolder>().config
        }
    }
}

impl InterfaceConfigHolder {
    fn write_to_disk(&mut self) {
        self.write_task = None;
        let Ok(bytes) = serde_json::to_vec(&self.config) else {
            return;
        };
        _ = write_safe(&self.path, &bytes);
    }
}

pub(crate) fn try_read_json<T: std::fmt::Debug + Default + for <'de> Deserialize<'de>>(path: &Path) -> T {
    let Ok(data) = std::fs::read(path) else {
        return T::default();
    };
    serde_json::from_slice(&data).unwrap_or_default()
}

pub(crate) fn write_safe(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut temp = path.to_path_buf();
    temp.add_extension(format!("{}", rand::thread_rng().next_u32()));
    temp.add_extension("new");

    let mut temp_file = std::fs::File::create(&temp)?;

    temp_file.write_all(content)?;
    temp_file.flush()?;
    temp_file.sync_all()?;

    drop(temp_file);

    if let Err(err) = std::fs::rename(&temp, path) {
        _ = std::fs::remove_file(&temp);
        return Err(err);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_clamps_limits_for_readability() {
        let mut bg = CustomBackgroundConfig {
            position_x: -1.0,
            position_y: 2.5,
            opacity: 0.0,
            blur: 999.0,
            dim_strength: 1.0,
            video_speed: 10.0,
            ffmpeg_path: Some("   ".to_string()),
            ..Default::default()
        };
        bg.clamp_in_place();
        assert_eq!(bg.position_x, 0.0);
        assert_eq!(bg.position_y, 1.0);
        assert_eq!(bg.opacity, 0.05);
        assert_eq!(bg.blur, 40.0);
        assert_eq!(bg.dim_strength, 0.90);
        assert_eq!(bg.video_speed, 2.0);
        assert_eq!(bg.ffmpeg_path, None);

        let mut surfaces = SurfaceCustomizationConfig::default();
        surfaces.modals.opacity = 0.1;
        surfaces.dropdowns.opacity = 0.0;
        surfaces.inputs.opacity = 0.0;
        surfaces.sidebar.opacity = 0.0;
        surfaces.clamp_in_place();
        assert!(surfaces.modals.opacity >= 0.55);
        assert!(surfaces.dropdowns.opacity >= 0.60);
        assert!(surfaces.inputs.opacity >= 0.35);
        assert!(surfaces.sidebar.opacity >= 0.25);
    }

    #[test]
    fn old_interface_json_deserializes_with_defaults() {
        let legacy = r#"{"show_sidebar_icons":true}"#;
        let cfg: InterfaceConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(cfg.background, CustomBackgroundConfig::default());
        assert_eq!(cfg.surfaces, SurfaceCustomizationConfig::default());
    }
}
