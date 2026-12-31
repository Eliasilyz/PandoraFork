use std::sync::Arc;

use bridge::{
    message::{AccountCapesResult, AccountSkinResult, MessageToBackend, UrlOrFile},
    modal_action::ModalAction,
};
use futures::FutureExt;
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Icon, Sizable, StyledExt, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    notification::{Notification, NotificationType},
    popover::Popover,
    scroll::ScrollableElement,
    skeleton::Skeleton,
    slider::Slider,
    spinner::Spinner,
    v_flex,
};
use itertools::Either;
use once_cell::sync::Lazy;
use rustc_hash::FxHashMap;
use schema::{
    minecraft_profile::{SkinState, SkinVariant},
    unique_bytes::UniqueBytes,
};
use uuid::Uuid;

use crate::{
    component::{player_model_widget::PlayerModelWidget, shrinking_text::ShrinkingText},
    data_asset_loader::DataAssetLoader,
    entity::{DataEntities, account::AccountExt},
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    pages::page::Page,
    png_render_cache::ImageTransformation,
    skin_renderer::determine_skin_variant,
    skin_thumbnail_cache::SkinThumbnailCache,
};

const MAX_COLUMNS: usize = 4;
const MIN_CARD_WIDTH: f32 = 160.0;
const CARD_HEIGHT: f32 = 226.0;
const GRID_GAP: f32 = 16.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryTab {
    Skins,
    Capes,
}

pub struct SkinsPage {
    account_skins: FxHashMap<Uuid, AccountSkinResult>,
    account_capes: FxHashMap<Uuid, AccountCapesResult>,
    pending_login: Option<ModalAction>,
    applying_to_account: Option<Uuid>,
    request_account_skin: Option<Task<()>>,
    selected_skin: UniqueBytes,
    selected_cape: Option<(Uuid, Arc<str>)>,
    active_cape: Option<(Uuid, Arc<str>)>,
    pending_apply_cape: bool,
    active_tab: LibraryTab,
    view_popover_open: bool,
    player_model_widget: Entity<PlayerModelWidget>,
    skin_download_input: Entity<InputState>,
    copy_skin_input: Entity<InputState>,
    add_from_file_task: Task<()>,
    data: DataEntities,
    skin_thumbnail_cache: Entity<SkinThumbnailCache>,
}

static DEFAULT_SKIN: Lazy<UniqueBytes> =
    Lazy::new(|| UniqueBytes::new(include_bytes!("../../../../assets/images/default_skin.png")));

/// Responsive grid with up to 4 columns, 16px gaps, and fixed 226px card height.
/// Reduces column count automatically on narrower windows so cards do not get squished.
struct SkinCardGrid {
    interactivity: Interactivity,
    children: Vec<AnyElement>,
}

impl SkinCardGrid {
    fn new() -> Self {
        Self {
            interactivity: Interactivity::default(),
            children: Vec::new(),
        }
    }

    fn compute_columns(width: f32) -> usize {
        for cols in (1..=MAX_COLUMNS).rev() {
            let required = cols as f32 * MIN_CARD_WIDTH + (cols.saturating_sub(1)) as f32 * GRID_GAP;
            if width >= required {
                return cols;
            }
        }
        1
    }
}

impl Styled for SkinCardGrid {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for SkinCardGrid {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl ParentElement for SkinCardGrid {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl IntoElement for SkinCardGrid {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SkinCardGrid {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.interactivity.source_location()
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let children_count = self.children.len();
        let layout_id = self.interactivity.request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            |style, window, _cx| {
                window.request_measured_layout(style, move |known, available_space, _window, _cx| {
                    let base_width = known.width.unwrap_or(match available_space.width {
                        AvailableSpace::Definite(pixels) => pixels,
                        AvailableSpace::MinContent => px(MIN_CARD_WIDTH),
                        AvailableSpace::MaxContent => {
                            px(MAX_COLUMNS as f32 * MIN_CARD_WIDTH
                                + (MAX_COLUMNS - 1) as f32 * GRID_GAP)
                        }
                    });

                    if children_count == 0 {
                        return size(base_width, px(0.0));
                    }

                    let cols = Self::compute_columns(base_width.as_f32());
                    let rows = (children_count + cols - 1) / cols;
                    let total_height =
                        rows as f32 * CARD_HEIGHT + (rows.saturating_sub(1)) as f32 * GRID_GAP;

                    size(base_width, px(total_height))
                })
            },
        );
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            bounds.size,
            window,
            cx,
            |_style, _scroll_offset, _hitbox, window, cx| {
                if self.children.is_empty() {
                    return;
                }

                let gap = px(GRID_GAP);
                let cols = Self::compute_columns(bounds.size.width.as_f32());
                let total_gap = gap * (cols.saturating_sub(1)) as f32;
                let card_width = ((bounds.size.width - total_gap) / cols as f32).max(px(1.0));
                let card_height = px(CARD_HEIGHT);

                for (index, child) in self.children.iter_mut().enumerate() {
                    let available = Size::new(
                        AvailableSpace::Definite(card_width),
                        AvailableSpace::Definite(card_height),
                    );
                    child.layout_as_root(available, window, cx);
                    let col = index % cols;
                    let row = index / cols;
                    let offset = Point::new(
                        (card_width + gap) * col as f32,
                        (card_height + gap) * row as f32,
                    );
                    child.prepaint_at(bounds.origin + offset, window, cx);
                }
            },
        );
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            None,
            window,
            cx,
            |_style, window, cx| {
                for child in &mut self.children {
                    child.paint(window, cx);
                }
            },
        );
    }
}

impl SkinsPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut App) -> Self {
        Self {
            account_skins: FxHashMap::default(),
            account_capes: FxHashMap::default(),
            pending_login: None,
            applying_to_account: None,
            request_account_skin: None,
            selected_skin: DEFAULT_SKIN.clone(),
            selected_cape: None,
            active_cape: None,
            pending_apply_cape: false,
            active_tab: LibraryTab::Skins,
            view_popover_open: false,
            player_model_widget: cx.new(|cx| PlayerModelWidget::new(cx, DEFAULT_SKIN.clone())),
            skin_download_input: cx.new(|cx| InputState::new(window, cx)),
            copy_skin_input: cx.new(|cx| InputState::new(window, cx)),
            add_from_file_task: Task::ready(()),
            data: data.clone(),
            skin_thumbnail_cache: SkinThumbnailCache::new(cx),
        }
    }

    fn can_request_account_skin(&self) -> bool {
        if self.request_account_skin.is_some() {
            return false;
        }
        !self.has_pending_login()
    }

    fn select_skin(&mut self, skin: UniqueBytes, variant: SkinVariant, cx: &mut Context<Self>) {
        self.selected_skin = skin.clone();
        self.player_model_widget.update(cx, |widget, cx| {
            widget.set_skin(cx, skin, variant);
        });
    }

    fn select_cape(&mut self, id: Uuid, url: Arc<str>) {
        self.selected_cape = Some((id, url));
        self.pending_apply_cape = true;
    }

    fn select_no_cape(&mut self, cx: &mut Context<Self>) {
        self.selected_cape = None;
        self.pending_apply_cape = false;
        self.player_model_widget.update(cx, |widget, cx| {
            widget.set_cape(cx, None);
        });
    }

    fn request_account_skin(&mut self, uuid: Uuid, cx: &mut Context<Self>) {
        self.pending_login = None;

        let (send, recv) = tokio::sync::oneshot::channel();
        self.data
            .backend_handle
            .send(MessageToBackend::GetAccountSkin {
                account: uuid,
                result: send,
            });
        let (send2, recv2) = tokio::sync::oneshot::channel();
        self.data
            .backend_handle
            .send(MessageToBackend::GetAccountCapes {
                account: uuid,
                result: send2,
            });

        self.request_account_skin = Some(cx.spawn(async move |page, cx| {
            let skin_result = recv.await;
            let capes_result = recv2.await;

            let _ = page.update(cx, move |page, cx| {
                let mut new_skin = None;
                if let Ok(skin_result) = skin_result {
                    if let AccountSkinResult::Success { skin, variant } = &skin_result {
                        if let Some(skin) = skin.clone() {
                            page.selected_skin = skin.clone();
                            new_skin = Some((skin, *variant));
                        }
                    }
                    page.account_skins.insert(uuid, skin_result);
                }

                page.active_cape = None;
                page.selected_cape = None;
                page.pending_apply_cape = false;
                if let Ok(capes_result) = capes_result {
                    if let AccountCapesResult::Success { capes } = &capes_result {
                        for cape in capes {
                            if cape.state == SkinState::Active {
                                page.active_cape = Some((cape.id, cape.url.clone()));
                                page.selected_cape = page.active_cape.clone();
                                page.pending_apply_cape = true;
                                break;
                            }
                        }
                    }
                    page.account_capes.insert(uuid, capes_result);
                }

                page.player_model_widget.update(cx, |widget, cx| {
                    if let Some((skin, variant)) = new_skin {
                        widget.set_skin_and_cape(cx, skin, variant, None);
                    } else {
                        widget.set_cape(cx, None);
                    }
                });
                page.applying_to_account = None;
                page.request_account_skin = None;
                cx.notify();
            });
        }));
    }

    fn has_pending_login(&self) -> bool {
        if let Some(pending_login) = &self.pending_login {
            !pending_login.get_finished_at().is_some() && !pending_login.has_requested_cancel()
        } else {
            false
        }
    }

    fn open_add_from_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t::skins::select_skin().into()),
        });

        let entity = cx.entity();
        self.add_from_file_task = window.spawn(cx, async move |cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            _ = cx.update_window_entity(&entity, move |this, window, cx| match result {
                Ok(Some(paths)) => {
                    for path in paths {
                        this.data
                            .backend_handle
                            .send(MessageToBackend::AddToSkinLibrary {
                                source: UrlOrFile::File { path },
                            });
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    let notification = Notification::new()
                        .autohide(false)
                        .with_type(NotificationType::Error)
                        .title(format!("{}", error));
                    window.push_notification(notification, cx);
                }
            });
        });
    }

    fn open_copy_from_player_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.copy_skin_input.clone();
        let backend_handle = self.data.backend_handle.clone();
        input.update(cx, |state, cx| {
            state.focus(window, cx);
        });

        crate::modals::open_dialog(window, cx, move |dialog, _, _| {
            let input_for_ok = input.clone();
            let backend_for_ok = backend_handle.clone();
            let input_for_btn = input.clone();
            let backend_for_btn = backend_handle.clone();

            dialog
                .title(t::skins::copy_from_player())
                .on_ok(move |_, _, cx| {
                    let value = input_for_ok.read(cx).value();
                    let username: Arc<str> = value.into();
                    if !username.trim().is_empty() {
                        backend_for_ok.send(MessageToBackend::CopyPlayerSkin { username });
                    }
                    true
                })
                .child(
                    v_flex()
                        .gap_3()
                        .child(Input::new(&input).w_full())
                        .child(
                            h_flex().w_full().justify_end().gap_2().child(
                                Button::new("copy-skin-confirm")
                                    .label(t::skins::copy())
                                    .success()
                                    .on_click(move |_, window, cx| {
                                        let value = input_for_btn.read(cx).value();
                                        let username: Arc<str> = value.into();
                                        if !username.trim().is_empty() {
                                            backend_for_btn
                                                .send(MessageToBackend::CopyPlayerSkin { username });
                                        }
                                        window.close_all_dialogs(cx);
                                    }),
                            ),
                        ),
                )
        });
    }

    fn open_add_from_url_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.skin_download_input.clone();
        let backend_handle = self.data.backend_handle.clone();
        input.update(cx, |state, cx| {
            state.focus(window, cx);
        });

        crate::modals::open_dialog(window, cx, move |dialog, _, _| {
            let input_for_ok = input.clone();
            let backend_for_ok = backend_handle.clone();
            let input_for_btn = input.clone();
            let backend_for_btn = backend_handle.clone();

            dialog
                .title(t::skins::add_from_url())
                .on_ok(move |_, _, cx| {
                    let value = input_for_ok.read(cx).value();
                    let url: Arc<str> = value.into();
                    if !url.trim().is_empty() {
                        backend_for_ok.send(MessageToBackend::AddToSkinLibrary {
                            source: UrlOrFile::Url { url },
                        });
                    }
                    true
                })
                .child(
                    v_flex()
                        .gap_3()
                        .child(Input::new(&input).w_full())
                        .child(
                            h_flex().w_full().justify_end().gap_2().child(
                                Button::new("download-skin-confirm")
                                    .label(t::skins::download())
                                    .success()
                                    .on_click(move |_, window, cx| {
                                        let value = input_for_btn.read(cx).value();
                                        let url: Arc<str> = value.into();
                                        if !url.trim().is_empty() {
                                            backend_for_btn.send(
                                                MessageToBackend::AddToSkinLibrary {
                                                    source: UrlOrFile::Url { url },
                                                },
                                            );
                                        }
                                        window.close_all_dialogs(cx);
                                    }),
                            ),
                        ),
                )
        });
    }

    fn confirm_delete_selected_skin(
        &mut self,
        skin: UniqueBytes,
        active_skin: Option<UniqueBytes>,
        active_skin_variant: Option<SkinVariant>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page_entity = cx.entity();
        crate::modals::open_dialog(window, cx, move |dialog, _, _| {
            let page_entity_confirm = page_entity.clone();
            let skin_confirm = skin.clone();
            let active_skin_confirm = active_skin.clone();

            dialog
                .title("Delete skin")
                .child(
                    v_flex()
                        .gap_4()
                        .child("Are you sure you want to remove this skin from your library?")
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("cancel-delete-skin")
                                        .label("Cancel")
                                        .outline()
                                        .on_click(|_, window, cx| {
                                            window.close_all_dialogs(cx);
                                        }),
                                )
                                .child(
                                    Button::new("confirm-delete-skin")
                                        .label("Delete")
                                        .danger()
                                        .on_click(move |_, window, cx| {
                                            page_entity_confirm.update(cx, |page, cx| {
                                                page.data.backend_handle.send(
                                                    MessageToBackend::RemoveFromSkinLibrary {
                                                        skin: skin_confirm.clone(),
                                                    },
                                                );
                                                if skin_confirm == page.selected_skin {
                                                    if let Some(active) =
                                                        active_skin_confirm.clone()
                                                    {
                                                        let variant = active_skin_variant
                                                            .unwrap_or_else(|| {
                                                                determine_skin_variant(&active)
                                                                    .unwrap_or(SkinVariant::Classic)
                                                            });
                                                        page.select_skin(active, variant, cx);
                                                    }
                                                }
                                                cx.notify();
                                            });
                                            window.close_all_dialogs(cx);
                                        }),
                                ),
                        ),
                )
        });
    }

    fn selected_colors(cx: &App) -> (Hsla, Hsla) {
        let theme = cx.theme();
        let accent_blue = theme.info;
        let bg = accent_blue.alpha(if theme.is_dark() { 0.16 } else { 0.12 });
        (bg, accent_blue)
    }

    fn in_use_badge(cx: &App) -> AnyElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_0p5()
            .rounded(px(999.0))
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .font_medium()
            .text_color(theme.foreground)
            .whitespace_nowrap()
            .child("In use")
            .into_any_element()
    }
}

impl Page for SkinsPage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for SkinsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let radius = theme.radius;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary_bg = theme.secondary;
        let foreground = theme.foreground;
        let surface_bg = theme.background;
        let card_hover = crate::theme_surfaces::card_hover_bg(cx);
        let secondary_skeleton = crate::theme_surfaces::card_skeleton_bg(cx);
        let (disabled_bg, disabled_border, disabled_fg) =
            crate::theme_surfaces::disabled_button_colors(cx);
        let (selected_bg, selected_border) = Self::selected_colors(cx);

        if self.pending_apply_cape
            && let Some((_, cape_url)) = &self.selected_cape
        {
            let uri: SharedUri = SharedString::new(cape_url.clone()).into();
            let bytes = window
                .use_asset::<DataAssetLoader>(&Resource::Uri(uri), cx)
                .flatten();
            if let Some(bytes) = bytes {
                self.player_model_widget.update(cx, |widget, cx| {
                    widget.set_cape(cx, Some(bytes));
                });
                self.pending_apply_cape = false;
            }
        }

        let mut active_skin: Option<UniqueBytes> = None;
        let mut active_skin_variant: Option<SkinVariant> = None;
        let mut account_capes: Vec<schema::minecraft_profile::MinecraftProfileCape> = Vec::new();
        let mut has_account_capes_loaded = false;
        let controls: AnyElement;

        if let Some(account) = &self.data.accounts.read(cx).selected_account {
            let uuid = account.uuid;
            let username = account.username(InterfaceConfig::get(cx).hide_usernames);

            if let Some(AccountCapesResult::Success { capes }) = self.account_capes.get(&uuid) {
                account_capes = capes.clone();
                has_account_capes_loaded = true;
            }

            if account.offline {
                controls = div()
                    .text_sm()
                    .text_color(muted)
                    .child(t::skins::no_offline())
                    .into_any_element();
            } else if self.applying_to_account == Some(uuid) {
                if let Some(AccountSkinResult::Success { skin, variant }) =
                    self.account_skins.get(&uuid)
                {
                    active_skin = skin.clone();
                    active_skin_variant = Some(*variant);
                }

                controls = h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        Button::new("reset-changes")
                            .label(t::common::reset())
                            .disabled(true)
                            .bg(disabled_bg)
                            .border_1()
                            .border_color(disabled_border)
                            .text_color(disabled_fg),
                    )
                    .child(
                        Button::new("apply-changes")
                            .flex_1()
                            .label(t::common::apply_changes())
                            .info()
                            .icon(Spinner::new())
                            .loading(true),
                    )
                    .into_any_element();
            } else {
                match self.account_skins.get(&uuid) {
                    Some(AccountSkinResult::Success { skin, variant }) => {
                        active_skin = skin.clone();
                        active_skin_variant = Some(*variant);
                        let selected_variant = self.player_model_widget.read(cx).get_variant();
                        let can_apply_changes = if let Some(skin) = skin {
                            *skin != self.selected_skin
                                || *variant != selected_variant
                                || self.active_cape != self.selected_cape
                        } else {
                            self.active_cape != self.selected_cape
                        };

                        let apply_btn = Button::new("apply-changes")
                            .flex_1()
                            .label(if can_apply_changes {
                                t::common::apply_changes().into()
                            } else {
                                SharedString::from("Applied")
                            })
                            .disabled(!can_apply_changes)
                            .when(can_apply_changes, |b| b.info())
                            .when(!can_apply_changes, |b| {
                                b.bg(disabled_bg)
                                    .border_1()
                                    .border_color(disabled_border)
                                    .text_color(disabled_fg)
                            })
                            .on_click({
                                let skin = skin.clone();
                                cx.listener(move |page, _, _, cx| {
                                    if let Some(skin) = &skin
                                        && skin != &page.selected_skin
                                    {
                                        page.data.backend_handle.send(
                                            MessageToBackend::SetAccountSkin {
                                                account: uuid,
                                                skin: page.selected_skin.clone(),
                                                variant: selected_variant,
                                            },
                                        );
                                    }
                                    if page.active_cape != page.selected_cape {
                                        page.data.backend_handle.send(
                                            MessageToBackend::SetAccountCape {
                                                account: uuid,
                                                cape: page
                                                    .selected_cape
                                                    .as_ref()
                                                    .map(|(id, _)| *id),
                                            },
                                        );
                                    }
                                    page.applying_to_account = Some(uuid);
                                    page.request_account_skin(uuid, cx);
                                    cx.notify();
                                })
                            });

                        controls = h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                Button::new("reset-changes")
                                    .label(t::common::reset())
                                    .disabled(!can_apply_changes)
                                    .when(!can_apply_changes, |b| {
                                        b.bg(disabled_bg)
                                            .border_1()
                                            .border_color(disabled_border)
                                            .text_color(disabled_fg)
                                    })
                                    .on_click({
                                        let skin = skin.clone();
                                        let variant = *variant;
                                        cx.listener(move |page, _, _, cx| {
                                            if let Some((cape_id, cape_url)) = &page.active_cape {
                                                page.select_cape(*cape_id, cape_url.clone());
                                            } else {
                                                page.select_no_cape(cx);
                                            }

                                            if let Some(skin) = skin.clone() {
                                                page.select_skin(skin, variant, cx);
                                            }
                                            cx.notify();
                                        })
                                    }),
                            )
                            .child(apply_btn)
                            .into_any_element();
                    }
                    Some(AccountSkinResult::NeedsLogin) => {
                        controls = Button::new("login")
                            .w_full()
                            .label(t::skins::login_to_view_edit(&username))
                            .info()
                            .on_click(cx.listener(move |page, _, window, cx| {
                                let modal_action = ModalAction::default();
                                page.pending_login = Some(modal_action.clone());
                                page.account_skins.remove(&uuid);
                                page.account_capes.remove(&uuid);

                                page.data.backend_handle.send(MessageToBackend::Login {
                                    account: uuid,
                                    modal_action: modal_action.clone(),
                                });

                                let title: SharedString = t::login::title().into();
                                crate::modals::generic::show_modal(
                                    window,
                                    cx,
                                    title,
                                    t::login::error().into(),
                                    modal_action,
                                );
                            }))
                            .into_any_element();
                    }
                    Some(AccountSkinResult::UnableToLoadSkin) => {
                        controls = div()
                            .text_sm()
                            .text_color(muted)
                            .child(t::skins::unable_to_load(&username))
                            .into_any_element();
                    }
                    None => {
                        if self.can_request_account_skin() {
                            self.request_account_skin(uuid, cx);
                        }
                        controls = div()
                            .text_sm()
                            .text_color(muted)
                            .child(t::skins::loading(&username))
                            .into_any_element();
                    }
                }
            }
        } else {
            controls = div()
                .text_sm()
                .text_color(muted)
                .child(t::skins::select_account())
                .into_any_element();
        }

        let skin_library = self.data.use_skin_library(cx).cloned();
        let sort_descending = InterfaceConfig::get(cx).skin_list_sort_desc;
        let show_3d = InterfaceConfig::get(cx).skin_list_show_3d;

        let is_selected_in_library = skin_library
            .as_ref()
            .is_some_and(|lib| lib.skins.iter().any(|s| s == &self.selected_skin));
        let is_selected_active_skin = active_skin
            .as_ref()
            .is_some_and(|s| s == &self.selected_skin);
        let can_delete_selected = is_selected_in_library && !is_selected_active_skin;

        // Read preview widget state for header popover & Classic/Slim segmented control.
        let (
            selected_variant,
            yaw,
            pitch,
            animating_yaw,
            animating_pitch,
            animating_animation,
            yaw_slider,
            pitch_slider,
            anim_slider,
        ) = {
            let widget = self.player_model_widget.read(cx);
            let (yaw, pitch) = widget.yaw_pitch(cx);
            (
                widget.get_variant(),
                yaw,
                pitch,
                widget.is_animating_yaw(),
                widget.is_animating_pitch(),
                widget.is_animating_animation(),
                widget.yaw_slider_state().clone(),
                widget.pitch_slider_state().clone(),
                widget.animation_slider_state().clone(),
            )
        };
        let viewport = self
            .player_model_widget
            .update(cx, |widget, cx| widget.render_viewport(window, cx));

        // Selected cape display label
        let selected_cape_name: SharedString = match &self.selected_cape {
            Some((selected_id, _)) => account_capes
                .iter()
                .find(|c| c.id == *selected_id)
                .map(|c| c.alias.clone().into())
                .unwrap_or_else(|| "Selected".into()),
            None => "None".into(),
        };

        // Preview panel (left column)
        let widget_entity_yaw = self.player_model_widget.clone();
        let widget_entity_pitch = self.player_model_widget.clone();
        let widget_entity_anim = self.player_model_widget.clone();
        let view_popover = Popover::new("model-view-popover")
            .open(self.view_popover_open)
            .on_open_change(cx.listener(|page, open, _, cx| {
                page.view_popover_open = *open;
                cx.notify();
            }))
            .trigger(
                Button::new("view-controls-btn")
                    .label("View")
                    .icon(PandoraIcon::SlidersVertical)
                    .outline()
                    .small(),
            )
            .p_3()
            .w(px(260.0))
            .gap_3()
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .text_sm()
                            .child(t::skins::player_model::yaw(yaw as i32))
                            .child(
                                Button::new("play-yaw-popover")
                                    .compact()
                                    .small()
                                    .icon(PandoraIcon::pause_play(animating_yaw))
                                    .on_click(move |_, _, cx| {
                                        widget_entity_yaw.update(cx, |w, cx| {
                                            w.toggle_yaw_animation(cx);
                                        });
                                    }),
                            ),
                    )
                    .child(Slider::new(&yaw_slider)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .text_sm()
                            .child(t::skins::player_model::pitch(pitch as i32))
                            .child(
                                Button::new("play-pitch-popover")
                                    .compact()
                                    .small()
                                    .icon(PandoraIcon::pause_play(animating_pitch))
                                    .on_click(move |_, _, cx| {
                                        widget_entity_pitch.update(cx, |w, cx| {
                                            w.toggle_pitch_animation(cx);
                                        });
                                    }),
                            ),
                    )
                    .child(Slider::new(&pitch_slider)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .text_sm()
                            .child(t::skins::player_model::animation())
                            .child(
                                Button::new("play-anim-popover")
                                    .compact()
                                    .small()
                                    .icon(PandoraIcon::pause_play(animating_animation))
                                    .on_click(move |_, _, cx| {
                                        widget_entity_anim.update(cx, |w, cx| {
                                            w.toggle_animation(cx);
                                        });
                                    }),
                            ),
                    )
                    .child(Slider::new(&anim_slider)),
            );

        let widget_classic = self.player_model_widget.clone();
        let widget_slim = self.player_model_widget.clone();
        let variant_segmented = h_flex()
            .w_full()
            .p_1()
            .gap_1()
            .rounded(radius)
            .bg(secondary_bg.alpha(0.65))
            .border_1()
            .border_color(border)
            .child(
                div()
                    .id("variant-classic")
                    .flex_1()
                    .py_1()
                    .rounded(radius)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .font_medium()
                    .when(selected_variant == SkinVariant::Classic, |this| {
                        this.bg(surface_bg)
                            .border_1()
                            .border_color(border)
                            .text_color(foreground)
                    })
                    .when(selected_variant != SkinVariant::Classic, |this| {
                        this.text_color(muted)
                            .hover(move |style| style.text_color(foreground))
                    })
                    .child(t::skins::player_model::classic())
                    .on_click(move |_, _, cx| {
                        widget_classic.update(cx, |w, cx| {
                            w.set_variant(cx, SkinVariant::Classic);
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .id("variant-slim")
                    .flex_1()
                    .py_1()
                    .rounded(radius)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .font_medium()
                    .when(selected_variant == SkinVariant::Slim, |this| {
                        this.bg(surface_bg)
                            .border_1()
                            .border_color(border)
                            .text_color(foreground)
                    })
                    .when(selected_variant != SkinVariant::Slim, |this| {
                        this.text_color(muted)
                            .hover(move |style| style.text_color(foreground))
                    })
                    .child(t::skins::player_model::slim())
                    .on_click(move |_, _, cx| {
                        widget_slim.update(cx, |w, cx| {
                            w.set_variant(cx, SkinVariant::Slim);
                            cx.notify();
                        });
                    }),
            );

        let cape_row = h_flex()
            .id("preview-cape-row")
            .w_full()
            .px_3()
            .py_2()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .items_center()
            .justify_between()
            .text_sm()
            .hover(move |style| style.bg(card_hover))
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_color(muted).child("Cape:"))
                    .child(
                        div()
                            .min_w_0()
                            .font_medium()
                            .text_color(foreground)
                            .child(ShrinkingText::new(selected_cape_name)),
                    ),
            )
            .child(
                Icon::new(PandoraIcon::ChevronRight)
                    .text_color(muted)
                    .size_4(),
            )
            .on_click(cx.listener(|page, _, _, cx| {
                page.active_tab = LibraryTab::Capes;
                cx.notify();
            }));

        let preview_panel = crate::theme_surfaces::style_card(
            v_flex()
                .w(px(300.0))
                .flex_shrink_0()
                .h_full()
                .p_4()
                .gap_3()
                .overflow_hidden(),
            px(14.0),
            cx,
        )
        .child(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex().min_w_0().flex_1().when(is_selected_active_skin, |this| {
                        this.child(Self::in_use_badge(cx))
                    }),
                )
                .child(view_popover),
        )
        .child(viewport)
        .child(
            v_flex()
                .w_full()
                .flex_shrink_0()
                .gap_2p5()
                .child(variant_segmented)
                .child(cape_row)
                .child(controls),
        );

        // Right column header: Tabs ("Skins" | "Capes") on left, menus on right (Skins tab only).
        let tabs = h_flex()
            .p_1()
            .gap_1()
            .rounded(radius)
            .bg(secondary_bg.alpha(0.65))
            .border_1()
            .border_color(border)
            .child(
                div()
                    .id("tab-skins")
                    .px_3()
                    .py_1()
                    .rounded(radius)
                    .cursor_pointer()
                    .text_sm()
                    .font_medium()
                    .when(self.active_tab == LibraryTab::Skins, |this| {
                        this.bg(surface_bg)
                            .border_1()
                            .border_color(border)
                            .text_color(foreground)
                    })
                    .when(self.active_tab != LibraryTab::Skins, |this| {
                        this.text_color(muted)
                            .hover(move |style| style.text_color(foreground))
                    })
                    .child(t::skins::title())
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.active_tab = LibraryTab::Skins;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("tab-capes")
                    .px_3()
                    .py_1()
                    .rounded(radius)
                    .cursor_pointer()
                    .text_sm()
                    .font_medium()
                    .when(self.active_tab == LibraryTab::Capes, |this| {
                        this.bg(surface_bg)
                            .border_1()
                            .border_color(border)
                            .text_color(foreground)
                    })
                    .when(self.active_tab != LibraryTab::Capes, |this| {
                        this.text_color(muted)
                            .hover(move |style| style.text_color(foreground))
                    })
                    .child(t::skins::capes())
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.active_tab = LibraryTab::Capes;
                        cx.notify();
                    })),
            );

        let self_entity = cx.entity();
        let right_actions = h_flex().gap_2().items_center().when(
            self.active_tab == LibraryTab::Skins,
            |this| {
                let folder = skin_library.as_ref().map(|lib| lib.folder.clone());
                let selected_skin_for_delete = self.selected_skin.clone();
                let active_skin_for_delete = active_skin.clone();
                let more_menu = Button::new("skins-more-menu")
                    .icon(PandoraIcon::Ellipsis)
                    .outline()
                    .small()
                    .dropdown_menu_with_anchor(Anchor::TopRight, {
                        let self_entity = self_entity.clone();
                        move |menu, _, _| {
                            let sort_label = if sort_descending {
                                t::skins::sort::oldest_first()
                            } else {
                                t::skins::sort::newest_first()
                            };
                            let view_label = if show_3d {
                                t::skins::switch_view::texture()
                            } else {
                                t::skins::switch_view::model()
                            };

                            let folder_for_click = folder.clone();
                            let has_folder = folder_for_click.is_some();
                            let self_entity_del = self_entity.clone();
                            let skin_del = selected_skin_for_delete.clone();
                            let active_del = active_skin_for_delete.clone();

                            menu.item(PopupMenuItem::new(sort_label).on_click(
                                |_, _, cx| {
                                    InterfaceConfig::get_mut(cx).skin_list_sort_desc ^= true;
                                },
                            ))
                            .item(PopupMenuItem::new(view_label).on_click(|_, _, cx| {
                                InterfaceConfig::get_mut(cx).skin_list_show_3d ^= true;
                            }))
                            .item(
                                PopupMenuItem::new(t::skins::open_folder())
                                    .disabled(!has_folder)
                                    .on_click(move |_, window, cx| {
                                        if let Some(folder) = &folder_for_click {
                                            crate::open_folder(folder, window, cx);
                                        }
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("Delete selected")
                                    .disabled(!can_delete_selected)
                                    .on_click(move |_, window, cx| {
                                        if can_delete_selected {
                                            self_entity_del.update(cx, |page, cx| {
                                                page.confirm_delete_selected_skin(
                                                    skin_del.clone(),
                                                    active_del.clone(),
                                                    active_skin_variant,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                        }
                    });

                let add_menu = Button::new("add-skin-menu")
                    .label("Add skin")
                    .icon(PandoraIcon::Plus)
                    .outline()
                    .small()
                    .dropdown_menu_with_anchor(Anchor::TopRight, {
                        let self_entity = self_entity.clone();
                        move |menu, _, _| {
                            let e_file = self_entity.clone();
                            let e_copy = self_entity.clone();
                            let e_url = self_entity.clone();

                            menu.item(
                                PopupMenuItem::new(t::skins::add_from_file()).on_click(
                                    move |_, window, cx| {
                                        e_file.update(cx, |page, cx| {
                                            page.open_add_from_file(window, cx);
                                        });
                                    },
                                ),
                            )
                            .item(
                                PopupMenuItem::new(t::skins::copy_from_player()).on_click(
                                    move |_, window, cx| {
                                        e_copy.update(cx, |page, cx| {
                                            page.open_copy_from_player_dialog(window, cx);
                                        });
                                    },
                                ),
                            )
                            .item(
                                PopupMenuItem::new(t::skins::add_from_url()).on_click(
                                    move |_, window, cx| {
                                        e_url.update(cx, |page, cx| {
                                            page.open_add_from_url_dialog(window, cx);
                                        });
                                    },
                                ),
                            )
                        }
                    });

                this.child(more_menu).child(add_menu)
            },
        );

        // Right column scrollable grid
        let grid_content: AnyElement = match self.active_tab {
            LibraryTab::Skins => {
                let skin_library_iter = skin_library.iter().flat_map(|l| {
                    if sort_descending {
                        Either::Left(l.skins.iter().rev())
                    } else {
                        Either::Right(l.skins.iter())
                    }
                });
                let skins = active_skin.iter().chain(skin_library_iter).enumerate();

                let cards = skins.filter_map(|(i, skin)| {
                    let selected = &self.selected_skin == skin;
                    let active = active_skin.as_ref().is_some_and(|a| a == skin);
                    if active && i > 0 {
                        return None;
                    }

                    let variant = if active
                        && let Some(v) = active_skin_variant
                    {
                        v
                    } else {
                        determine_skin_variant(skin).unwrap_or(SkinVariant::Classic)
                    };

                    let skin_child: AnyElement = if show_3d {
                        let thumbnail = self.skin_thumbnail_cache.update(cx, |cache, cx| {
                            cache.get_or_queue(skin, variant, cx)
                        });
                        if let Some(img) = thumbnail {
                            gpui::img(img)
                                .h(px(196.0))
                                .w(px(116.0))
                                .object_fit(ObjectFit::Contain)
                                .into_any_element()
                        } else {
                            Skeleton::new()
                                .h(px(196.0))
                                .w(px(116.0))
                                .bg(secondary_skeleton)
                                .into_any_element()
                        }
                    } else {
                        crate::png_render_cache::render_with_transform(
                            skin.clone(),
                            ImageTransformation::ResizeToWidth { width: 128 },
                            cx,
                        )
                        .into_any_element()
                    };

                    let base_card = if selected {
                        div()
                            .relative()
                            .bg(selected_bg)
                            .border_2()
                            .border_color(selected_border)
                            .rounded(radius)
                    } else {
                        crate::theme_surfaces::style_card(div(), radius, cx)
                            .hover(move |style| style.bg(card_hover))
                    };

                    Some(
                        base_card
                            .id(("select-skin", i))
                            .size_full()
                            .cursor_pointer()
                            .p_3()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .when(active, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .top_2()
                                        .right_2()
                                        .child(Self::in_use_badge(cx)),
                                )
                            })
                            .child(skin_child)
                            .on_click({
                                let skin = skin.clone();
                                cx.listener(move |page, _, _, cx| {
                                    let variant = if active
                                        && let Some(active_skin_variant) = active_skin_variant
                                    {
                                        active_skin_variant
                                    } else {
                                        determine_skin_variant(&skin)
                                            .unwrap_or(SkinVariant::Classic)
                                    };
                                    page.select_skin(skin.clone(), variant, cx);
                                    cx.notify();
                                })
                            })
                            .into_any_element(),
                    )
                });

                SkinCardGrid::new().w_full().children(cards).into_any_element()
            }
            LibraryTab::Capes => {
                if !has_account_capes_loaded {
                    div()
                        .w_full()
                        .py_8()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(muted)
                        .child("No capes available for the selected account")
                        .into_any_element()
                } else {
                    const TRANSFORM: ImageTransformation = ImageTransformation::CropAndScale {
                        min_x: 1,
                        min_y: 1,
                        width: 10,
                        height: 16,
                        scale: 7,
                    };

                    let no_cape_selected = self.selected_cape.is_none();
                    let no_cape_active = self.active_cape.is_none();
                    let no_cape_card = if no_cape_selected {
                        div()
                            .relative()
                            .bg(selected_bg)
                            .border_2()
                            .border_color(selected_border)
                            .rounded(radius)
                    } else {
                        crate::theme_surfaces::style_card(div(), radius, cx)
                            .hover(move |style| style.bg(card_hover))
                    }
                    .id("select-no-cape")
                    .size_full()
                    .cursor_pointer()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .items_center()
                    .justify_center()
                    .when(no_cape_active, |this| {
                        this.child(
                            div()
                                .absolute()
                                .top_2()
                                .right_2()
                                .child(Self::in_use_badge(cx)),
                        )
                    })
                    .child(
                        Icon::new(PandoraIcon::EyeOff)
                            .size_8()
                            .text_color(muted),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(foreground)
                            .child("No cape"),
                    )
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.select_no_cape(cx);
                        cx.notify();
                    }))
                    .into_any_element();

                    let cape_cards = account_capes.iter().enumerate().map(|(i, cape)| {
                        let selected =
                            self.selected_cape.as_ref().map(|(id, _)| *id) == Some(cape.id);
                        let active =
                            self.active_cape.as_ref().map(|(id, _)| *id) == Some(cape.id);

                        let base_card = if selected {
                            div()
                                .relative()
                                .bg(selected_bg)
                                .border_2()
                                .border_color(selected_border)
                                .rounded(radius)
                        } else {
                            crate::theme_surfaces::style_card(div(), radius, cx)
                                .hover(move |style| style.bg(card_hover))
                        };

                        let uri: SharedUri = SharedString::new(cape.url.clone()).into();
                        let bytes = cx
                            .fetch_asset::<DataAssetLoader>(&Resource::Uri(uri))
                            .0
                            .now_or_never()
                            .flatten();
                        let cape_img = if let Some(bytes) = bytes {
                            crate::png_render_cache::render_with_transform(bytes, TRANSFORM, cx)
                                .into_any_element()
                        } else {
                            Skeleton::new()
                                .w(px(70.0))
                                .h(px(112.0))
                                .bg(secondary_skeleton)
                                .into_any_element()
                        };

                        base_card
                            .id(("select-cape", i))
                            .size_full()
                            .cursor_pointer()
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .items_center()
                            .justify_center()
                            .when(active, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .top_2()
                                        .right_2()
                                        .child(Self::in_use_badge(cx)),
                                )
                            })
                            .child(cape_img)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_center()
                                    .text_sm()
                                    .font_medium()
                                    .text_color(foreground)
                                    .child(ShrinkingText::new(cape.alias.clone().into())),
                            )
                            .on_click({
                                let cape_url = cape.url.clone();
                                let uuid = cape.id;
                                cx.listener(move |page, _, _, cx| {
                                    page.select_cape(uuid, cape_url.clone());
                                    cx.notify();
                                })
                            })
                            .into_any_element()
                    });

                    SkinCardGrid::new()
                        .w_full()
                        .child(no_cape_card)
                        .children(cape_cards)
                        .into_any_element()
                }
            }
        };

        let library = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .gap_4()
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(tabs)
                    .child(right_actions),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .drag_over(|style, _: &ExternalPaths, _, cx| {
                        style.bg(cx.theme().accent.opacity(0.25))
                    })
                    .on_drop(cx.listener(|page, paths: &ExternalPaths, _window, _cx| {
                        for path in paths.paths() {
                            page.data
                                .backend_handle
                                .send(MessageToBackend::AddToSkinLibrary {
                                    source: UrlOrFile::File { path: path.clone() },
                                });
                        }
                    }))
                    .child(grid_content),
            );

        h_flex()
            .size_full()
            .px(px(24.0))
            .py(px(20.0))
            .gap(px(24.0))
            .overflow_hidden()
            .child(preview_panel)
            .child(library)
    }
}
