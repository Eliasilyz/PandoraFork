use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, supports_trash},
    message::MessageToBackend,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, Sizable, StyledExt, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    notification::{Notification, NotificationType},
    scroll::Scrollbar,
    spinner::Spinner,
    v_flex,
};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::{
    entity::instance::InstanceEntry,
    icon::PandoraIcon,
    interface_config::SurfaceKind,
    screenshots::{
        self, ScreenshotCacheKey, ScreenshotEntry, ScreenshotThumbnailCache,
    },
    theme_surfaces::{self, SurfaceBackdrop, SurfaceTheme},
};

const CARD_GAP: f32 = 12.0;
const MIN_CARD_WIDTH: f32 = 196.0;
const THUMB_HEIGHT: f32 = 114.0;
const CARD_FOOTER_HEIGHT: f32 = 34.0;
const GRID_PADDING_X: f32 = 16.0;
const WATCH_DEBOUNCE: Duration = Duration::from_millis(300);

enum ViewerImageState {
    Loading,
    Ready(Arc<RenderImage>),
    Failed(SharedString),
}

struct ContextMenuState {
    filename: String,
    position: Point<Pixels>,
}

pub struct InstanceScreenshotsSubpage {
    instance_id: InstanceID,
    screenshots_dir: Arc<Path>,
    backend_handle: BackendHandle,

    entries: Vec<ScreenshotEntry>,
    filtered_indices: Vec<usize>,
    loaded: bool,
    generation: u64,

    search_state: Entity<InputState>,
    _search_subscription: Subscription,
    scroll_handle: UniformListScrollHandle,
    grid_width: f32,

    // Full-size viewer state
    viewer_index: Option<usize>,
    viewer_image: ViewerImageState,
    viewer_focus: FocusHandle,
    _viewer_task: Option<Task<()>>,

    // Right-click context menu state
    context_menu: Option<ContextMenuState>,

    // Background tasks (dropped automatically when switching tabs or instances)
    _list_task: Option<Task<()>>,
    _watcher_task: Option<Task<()>>,
    _thumb_tasks: Vec<Task<()>>,
}

impl InstanceScreenshotsSubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let entry = instance.read(cx);
        let instance_id = entry.id;
        let screenshots_dir: Arc<Path> = entry.dot_minecraft_folder.join("screenshots").into();

        let search_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t::instance::screenshots::search_placeholder())
        });

        let search_subscription = cx.subscribe_in(
            &search_state,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.apply_filter(cx);
                    cx.notify();
                }
            },
        );

        let viewer_focus = cx.focus_handle();

        let mut this = Self {
            instance_id,
            screenshots_dir,
            backend_handle,
            entries: Vec::new(),
            filtered_indices: Vec::new(),
            loaded: false,
            generation: 0,
            search_state,
            _search_subscription: search_subscription,
            scroll_handle: UniformListScrollHandle::new(),
            grid_width: 0.0,
            viewer_index: None,
            viewer_image: ViewerImageState::Loading,
            viewer_focus,
            _viewer_task: None,
            context_menu: None,
            _list_task: None,
            _watcher_task: None,
            _thumb_tasks: Vec::new(),
        };

        this.refresh_list(cx);
        this.start_watching(cx);

        this
    }

    fn current_query(&self, cx: &App) -> String {
        self.search_state.read(cx).value().to_string()
    }

    fn apply_filter(&mut self, cx: &App) {
        let query = self.current_query(cx);
        let filtered = screenshots::filter_screenshots(&self.entries, &query);
        let mut indices = Vec::with_capacity(filtered.len());
        let needle = query.trim().to_ascii_lowercase();
        for (i, entry) in self.entries.iter().enumerate() {
            if needle.is_empty() || entry.lowercase_filename.contains(&needle) {
                indices.push(i);
            }
        }
        self.filtered_indices = indices;
    }

    fn refresh_list(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let dir = self.screenshots_dir.clone();

        self._list_task = Some(cx.spawn(async move |this, cx| {
            let new_entries = cx
                .background_executor()
                .spawn(async move { screenshots::list_screenshots(&dir) })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }

                let changed = !this.loaded || this.entries != new_entries;
                this.loaded = true;
                if !changed {
                    return;
                }

                let active_viewer_filename = this.viewer_filename().map(str::to_owned);
                this.entries = new_entries;
                this.apply_filter(cx);

                if let Some(filename) = active_viewer_filename {
                    if let Some(new_idx) = this
                        .filtered_indices
                        .iter()
                        .position(|&i| this.entries[i].filename == filename)
                    {
                        this.viewer_index = Some(new_idx);
                    } else {
                        this.close_viewer(cx);
                    }
                }

                // Prune finished thumbnail tasks to keep memory tidy.
                this._thumb_tasks.clear();
                cx.notify();
            });
        }));
    }

    fn start_watching(&mut self, cx: &mut Context<Self>) {
        let screenshots_dir = self.screenshots_dir.to_path_buf();
        let parent_dir = screenshots_dir.parent().map(Path::to_path_buf);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(4);

        let watcher_handle = cx.background_executor().spawn(async move {
            let tx_cb = tx.clone();
            let mut watcher: RecommendedWatcher = match notify::recommended_watcher(
                move |res: Result<Event, notify::Error>| {
                    if res.is_ok() {
                        let _ = tx_cb.try_send(());
                    }
                },
            ) {
                Ok(w) => w,
                Err(err) => {
                    log::warn!("Failed to initialize screenshot folder watcher: {err}");
                    return None;
                },
            };

            let target = if screenshots_dir.is_dir() {
                Some(screenshots_dir)
            } else {
                parent_dir.filter(|p| p.is_dir())
            };

            if let Some(dir) = target
                && let Err(err) = watcher.watch(&dir, RecursiveMode::NonRecursive)
            {
                log::warn!("Failed to watch screenshot directory {}: {err}", dir.display());
                return None;
            }

            Some(watcher)
        });

        self._watcher_task = Some(cx.spawn(async move |this, cx| {
            let _watcher = watcher_handle.await;
            if _watcher.is_none() {
                return;
            }

            while rx.recv().await.is_some() {
                // Debounce rapid bursts (e.g. game creating then finishing a PNG write).
                cx.background_executor().timer(WATCH_DEBOUNCE).await;
                while rx.try_recv().is_ok() {}

                let alive = this
                    .update(cx, |this, cx| {
                        this.refresh_list(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    fn compute_columns(&self) -> usize {
        let available = (self.grid_width - GRID_PADDING_X * 2.0).max(MIN_CARD_WIDTH);
        let cols = ((available + CARD_GAP) / (MIN_CARD_WIDTH + CARD_GAP)).floor() as usize;
        cols.max(1)
    }

    fn queue_thumbnail(&mut self, key: ScreenshotCacheKey, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        let (cached, failed, should_decode, cache_dir) = cx.update_global(|cache: &mut ScreenshotThumbnailCache, _| {
            if let Some(img) = cache.get(&key) {
                return (Some(img), false, false, PathBuf::new());
            }
            if cache.is_failed(&key) {
                return (None, true, false, PathBuf::new());
            }
            let started = cache.mark_in_flight(key.clone());
            (None, false, started, cache.disk_cache_dir())
        });

        if cached.is_some() || failed || !should_decode {
            return cached;
        }

        let task = cx.spawn(async move |this, cx| {
            let decode_key = key.clone();
            let result = cx
                .background_executor()
                .spawn(async move { screenshots::load_or_create_thumbnail(&cache_dir, &decode_key) })
                .await;

            let _ = cx.update_global(|cache: &mut ScreenshotThumbnailCache, cx| {
                match result {
                    Ok(frame) => {
                        let image = Arc::new(RenderImage::new([frame]));
                        cache.insert_ready(key, image, cx);
                    },
                    Err(err) => {
                        log::debug!("Failed to generate screenshot thumbnail for {}: {err}", key.path.display());
                        cache.mark_failed(key);
                    },
                }
            });

            let _ = this.update(cx, |_, cx| {
                cx.notify();
            });
        });

        self._thumb_tasks.push(task);
        None
    }

    fn viewer_filename(&self) -> Option<&str> {
        let idx = self.viewer_index?;
        let entry_idx = *self.filtered_indices.get(idx)?;
        Some(self.entries[entry_idx].filename.as_str())
    }

    fn open_viewer(&mut self, filtered_idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&entry_idx) = self.filtered_indices.get(filtered_idx) else {
            return;
        };
        let path = self.entries[entry_idx].path.clone();
        self.context_menu = None;
        self.viewer_index = Some(filtered_idx);
        self.viewer_image = ViewerImageState::Loading;
        self.viewer_focus.focus(window, cx);
        self.load_viewer_image(filtered_idx, path, cx);
        cx.notify();
    }

    fn load_viewer_image(&mut self, expected_idx: usize, path: PathBuf, cx: &mut Context<Self>) {
        self._viewer_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { screenshots::decode_full_image(&path) })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.viewer_index != Some(expected_idx) {
                    return;
                }
                this.viewer_image = match result {
                    Ok(img) => ViewerImageState::Ready(img),
                    Err(err) => ViewerImageState::Failed(err.into()),
                };
                cx.notify();
            });
        }));
    }

    fn close_viewer(&mut self, cx: &mut Context<Self>) {
        self.viewer_index = None;
        self.viewer_image = ViewerImageState::Loading;
        self._viewer_task = None;
        cx.notify();
    }

    fn navigate_viewer(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(current) = self.viewer_index else {
            return;
        };
        let len = self.filtered_indices.len();
        if len == 0 {
            self.close_viewer(cx);
            return;
        }
        let next = (current as isize + delta).clamp(0, (len - 1) as isize) as usize;
        if next == current {
            return;
        }
        let path = self.entries[self.filtered_indices[next]].path.clone();
        self.viewer_index = Some(next);
        self.viewer_image = ViewerImageState::Loading;
        self.load_viewer_image(next, path, cx);
        cx.notify();
    }

    fn copy_screenshot(&mut self, filename: String, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::CopyScreenshotToClipboard {
            id: self.instance_id,
            filename: Arc::from(filename),
            result: tx,
        });

        cx.spawn_in(window, async move |_, cx| {
            let result = rx.await.unwrap_or_else(|_| Err("Clipboard task was cancelled.".to_string()));
            let _ = cx.update(|window, cx| {
                let notification: Notification = match result {
                    Ok(()) => (NotificationType::Success, t::instance::screenshots::copied()).into(),
                    Err(err) => (
                        NotificationType::Error,
                        SharedString::new(t::instance::screenshots::copy_error(err)),
                    )
                        .into(),
                };
                window.push_notification(notification, cx);
            });
        })
        .detach();
    }

    fn reveal_screenshot(&mut self, filename: String, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.backend_handle.send(MessageToBackend::RevealScreenshot {
            id: self.instance_id,
            filename: Arc::from(filename),
        });
        cx.notify();
    }

    fn confirm_delete_screenshot(
        &mut self,
        filename: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        let can_trash = supports_trash();
        let entity = cx.entity().clone();
        let title: SharedString = t::instance::screenshots::delete_title(&filename).into();
        let filename_display = filename.clone();

        crate::modals::open_dialog(window, cx, move |dialog, _, cx| {
            let theme = cx.theme();
            let entity = entity.clone();
            let filename_for_ok = filename.clone();

            let body = if can_trash {
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .line_height(rems(1.3))
                            .child(t::instance::screenshots::delete_trash_body(&filename_display)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(t::instance::screenshots::delete_trash_hint()),
                    )
            } else {
                v_flex().gap_2().child(
                    div()
                        .line_height(rems(1.3))
                        .text_color(theme.danger)
                        .child(t::instance::screenshots::delete_permanent_body(
                            &filename_display,
                        )),
                )
            };

            let confirm_label: SharedString = if can_trash {
                t::instance::screenshots::move_to_trash().into()
            } else {
                t::instance::screenshots::delete_permanently().into()
            };

            dialog
                .title(title.clone())
                .overlay_closable(false)
                .child(body)
                .footer(
                    h_flex()
                        .gap_2()
                        .w_full()
                        .justify_end()
                        .child(
                            Button::new("cancel_delete_screenshot")
                                .label(t::common::cancel())
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("confirm_delete_screenshot")
                                .danger()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.execute_delete(
                                            filename_for_ok.clone(),
                                            can_trash,
                                            window,
                                            cx,
                                        );
                                    });
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn execute_delete(
        &mut self,
        filename: String,
        move_to_trash: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::DeleteScreenshot {
            id: self.instance_id,
            filename: Arc::from(filename.as_str()),
            move_to_trash,
            result: tx,
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("Delete task was cancelled.".to_string()));

            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(()) => {
                    if let Some(pos) = this.entries.iter().position(|e| e.filename == filename) {
                        let removed = this.entries.remove(pos);
                        cx.update_global(|cache: &mut ScreenshotThumbnailCache, cx| {
                            cache.remove_key(&removed.cache_key, cx);
                        });
                    }
                    let old_viewer_idx = this.viewer_index;
                    this.apply_filter(cx);

                    if let Some(old_idx) = old_viewer_idx {
                        if this.filtered_indices.is_empty() {
                            this.close_viewer(cx);
                        } else {
                            let next_idx = old_idx.min(this.filtered_indices.len() - 1);
                            let path = this.entries[this.filtered_indices[next_idx]].path.clone();
                            this.viewer_index = Some(next_idx);
                            this.viewer_image = ViewerImageState::Loading;
                            this.load_viewer_image(next_idx, path, cx);
                        }
                    }

                    let msg = if move_to_trash {
                        t::instance::screenshots::deleted_trash()
                    } else {
                        t::instance::screenshots::deleted_permanent()
                    };
                    let notification: Notification = (NotificationType::Success, msg).into();
                    window.push_notification(notification, cx);
                    cx.notify();
                },
                Err(err) => {
                    let notification: Notification = (
                        NotificationType::Error,
                        SharedString::new(t::instance::screenshots::delete_error(err)),
                    )
                        .into();
                    window.push_notification(notification.autohide(false), cx);
                },
            });
        })
        .detach();
    }

    fn render_rows(
        &mut self,
        range: std::ops::Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let columns = self.compute_columns();
        let total = self.filtered_indices.len();
        let mut rows = Vec::with_capacity(range.len());

        for row_idx in range {
            let start = row_idx * columns;
            let end = (start + columns).min(total);
            let mut row = h_flex()
                .w_full()
                .px(px(GRID_PADDING_X))
                .pb(px(CARD_GAP))
                .gap(px(CARD_GAP));

            for filtered_idx in start..end {
                let entry_idx = self.filtered_indices[filtered_idx];
                let entry = self.entries[entry_idx].clone();
                row = row.child(self.render_card(filtered_idx, entry, cx));
            }

            // Fill remaining slots in the last row so cards keep a consistent width.
            let filled = end.saturating_sub(start);
            for _ in filled..columns {
                row = row.child(div().flex_1().min_w_0());
            }

            rows.push(row.into_any_element());
        }

        rows
    }

    fn render_card(
        &mut self,
        filtered_idx: usize,
        entry: ScreenshotEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let thumb = self.queue_thumbnail(entry.cache_key.clone(), cx);
        let is_failed = cx.global::<ScreenshotThumbnailCache>().is_failed(&entry.cache_key);
        let skeleton_bg = theme_surfaces::card_skeleton_bg(cx);
        let badge_bg = theme_surfaces::card_badge_bg(cx);
        let hover_bg = theme_surfaces::card_hover_bg(cx);

        let filename_click = entry.filename.clone();
        let filename_copy = entry.filename.clone();
        let filename_reveal = entry.filename.clone();
        let filename_delete = entry.filename.clone();
        let filename_label: SharedString = entry.filename.clone().into();
        let size_label: SharedString = screenshots::format_file_size(entry.file_size).into();

        let group_name: SharedString = format!("screenshot-card-{filtered_idx}").into();

        let preview_content: AnyElement = if let Some(image) = thumb {
            gpui::img(image)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        } else if is_failed {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_1()
                .bg(badge_bg)
                .text_color(theme.muted_foreground)
                .child(PandoraIcon::Image)
                .child(
                    div()
                        .text_xs()
                        .child(t::instance::screenshots::invalid_image()),
                )
                .into_any_element()
        } else {
            div().size_full().bg(skeleton_bg).into_any_element()
        };

        let hover_actions = h_flex()
            .absolute()
            .top_1p5()
            .right_1p5()
            .gap_1()
            .opacity(0.0)
            .group_hover(group_name.clone(), |style| style.opacity(1.0))
            .child(
                Button::new(("ss-copy", filtered_idx))
                    .xsmall()
                    .secondary()
                    .icon(PandoraIcon::Copy)
                    .tooltip(t::instance::screenshots::copy())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.copy_screenshot(filename_copy.clone(), window, cx);
                    })),
            )
            .child(
                Button::new(("ss-reveal", filtered_idx))
                    .xsmall()
                    .secondary()
                    .icon(PandoraIcon::FolderOpen)
                    .tooltip(t::instance::screenshots::open_folder())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.reveal_screenshot(filename_reveal.clone(), cx);
                    })),
            )
            .child(
                Button::new(("ss-delete", filtered_idx))
                    .xsmall()
                    .danger()
                    .icon(PandoraIcon::Trash2)
                    .tooltip(t::instance::screenshots::delete())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.confirm_delete_screenshot(filename_delete.clone(), window, cx);
                    })),
            );

        let card = theme_surfaces::style_card(
            div().flex_1().min_w_0().overflow_hidden(),
            theme.radius,
            cx,
        )
        .group(group_name)
        .id(("screenshot-card", filtered_idx))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_viewer(filtered_idx, window, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.context_menu = Some(ContextMenuState {
                    filename: filename_click.clone(),
                    position: event.position,
                });
                cx.notify();
            }),
        )
        .child(
            v_flex()
                .w_full()
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(THUMB_HEIGHT))
                        .overflow_hidden()
                        .child(preview_content)
                        .child(hover_actions),
                )
                .child(
                    h_flex()
                        .h(px(CARD_FOOTER_HEIGHT))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .min_w_0()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .truncate()
                                .min_w_0()
                                .flex_1()
                                .child(filename_label),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .flex_shrink_0()
                                .child(size_label),
                        ),
                ),
        );

        card.into_any_element()
    }

    fn render_context_menu(&self, menu: &ContextMenuState, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let filename_copy = menu.filename.clone();
        let filename_reveal = menu.filename.clone();
        let filename_delete = menu.filename.clone();

        let dropdown_surface = SurfaceTheme::get(cx).dropdowns.clone();
        let panel = theme_surfaces::style_surface(
            div().min_w(px(168.0)).p_1().shadow_lg(),
            SurfaceKind::Dropdowns,
            theme.radius,
            cx,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    self.context_menu_item(
                        "ctx-copy",
                        PandoraIcon::Copy,
                        t::instance::screenshots::copy(),
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.copy_screenshot(filename_copy.clone(), window, cx);
                        }),
                        cx,
                    ),
                )
                .child(
                    self.context_menu_item(
                        "ctx-reveal",
                        PandoraIcon::FolderOpen,
                        t::instance::screenshots::open_folder(),
                        false,
                        cx.listener(move |this, _, _, cx| {
                            this.reveal_screenshot(filename_reveal.clone(), cx);
                        }),
                        cx,
                    ),
                )
                .child(div().h(px(1.0)).my_0p5().bg(dropdown_surface.border))
                .child(
                    self.context_menu_item(
                        "ctx-delete",
                        PandoraIcon::Trash2,
                        t::instance::screenshots::delete(),
                        true,
                        cx.listener(move |this, _, window, cx| {
                            this.confirm_delete_screenshot(filename_delete.clone(), window, cx);
                        }),
                        cx,
                    ),
                ),
        );

        div()
            .absolute()
            .inset_0()
            .id("screenshot-context-backdrop")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(menu.position.x)
                    .top(menu.position.y)
                    .child(panel),
            )
            .into_any_element()
    }

    fn context_menu_item(
        &self,
        id: &'static str,
        icon: PandoraIcon,
        label: &'static str,
        danger: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let text_color = if danger { theme.danger } else { theme.foreground };
        h_flex()
            .id(id)
            .px_2()
            .py_1p5()
            .gap_2()
            .items_center()
            .text_sm()
            .rounded(theme.radius)
            .text_color(text_color)
            .cursor_pointer()
            .hover(|s| s.bg(theme.list_hover))
            .on_click(on_click)
            .child(icon)
            .child(label)
            .into_any_element()
    }

    fn render_viewer(&self, filtered_idx: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let &entry_idx = self.filtered_indices.get(filtered_idx)?;
        let entry = &self.entries[entry_idx];
        let total = self.filtered_indices.len();
        let has_prev = filtered_idx > 0;
        let has_next = filtered_idx + 1 < total;

        let filename_copy = entry.filename.clone();
        let filename_reveal = entry.filename.clone();
        let filename_delete = entry.filename.clone();
        let filename_label: SharedString = entry.filename.clone().into();
        let counter_label: SharedString = format!("{} / {}", filtered_idx + 1, total).into();
        let size_label: SharedString = screenshots::format_file_size(entry.file_size).into();

        let theme = cx.theme();
        let modal_surface = SurfaceTheme::get(cx).modals.clone();
        let use_modal_blur = modal_surface.blur > 0.5 && crate::background::is_active(cx);

        let image_body: AnyElement = match &self.viewer_image {
            ViewerImageState::Loading => h_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Spinner::new())
                .child(t::instance::screenshots::loading())
                .into_any_element(),
            ViewerImageState::Ready(image) => gpui::img(image.clone())
                .max_w_full()
                .max_h_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            ViewerImageState::Failed(err) => v_flex()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(theme.muted_foreground)
                .child(PandoraIcon::Image)
                .child(div().text_sm().child(t::instance::screenshots::invalid_image()))
                .child(div().text_xs().child(err.clone()))
                .into_any_element(),
        };

        let toolbar = theme_surfaces::style_surface(
            h_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .justify_between()
                .flex_wrap(),
            SurfaceKind::TopBar,
            px(0.0),
            cx,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .text_sm()
                        .font_medium()
                        .truncate()
                        .min_w_0()
                        .child(filename_label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .flex_shrink_0()
                        .child(counter_label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .flex_shrink_0()
                        .child(size_label),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .flex_shrink_0()
                .child(
                    Button::new("viewer-copy")
                        .small()
                        .icon(PandoraIcon::Copy)
                        .label(t::instance::screenshots::copy())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.copy_screenshot(filename_copy.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new("viewer-reveal")
                        .small()
                        .icon(PandoraIcon::FolderOpen)
                        .label(t::instance::screenshots::open_folder())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.reveal_screenshot(filename_reveal.clone(), cx);
                        })),
                )
                .child(
                    Button::new("viewer-delete")
                        .small()
                        .danger()
                        .icon(PandoraIcon::Trash2)
                        .label(t::instance::screenshots::delete())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.confirm_delete_screenshot(filename_delete.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new("viewer-close")
                        .small()
                        .ghost()
                        .icon(PandoraIcon::Close)
                        .tooltip(t::instance::screenshots::close())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_viewer(cx);
                        })),
                ),
        );

        let overlay_bg = if theme.is_dark() {
            modal_surface.bg.alpha(modal_surface.bg.a.max(0.82))
        } else {
            modal_surface.bg.alpha(modal_surface.bg.a.max(0.88))
        };

        Some(
            v_flex()
                .absolute()
                .inset_0()
                .bg(overlay_bg)
                .when(use_modal_blur, |this| {
                    this.child(SurfaceBackdrop::new(SurfaceKind::Modals))
                })
                .track_focus(&self.viewer_focus)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            cx.stop_propagation();
                            this.close_viewer(cx);
                        },
                        "left" => {
                            cx.stop_propagation();
                            this.navigate_viewer(-1, cx);
                        },
                        "right" => {
                            cx.stop_propagation();
                            this.navigate_viewer(1, cx);
                        },
                        _ => {},
                    }
                }))
                .child(toolbar)
                .child(
                    h_flex()
                        .flex_1()
                        .w_full()
                        .min_h_0()
                        .p_3()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .id("viewer-backdrop")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_viewer(cx);
                        }))
                        .child(
                            Button::new("viewer-prev")
                                .icon(PandoraIcon::ChevronLeft)
                                .secondary()
                                .disabled(!has_prev)
                                .tooltip(t::instance::screenshots::previous())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.navigate_viewer(-1, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .min_w_0()
                                .min_h_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .id("viewer-image-container")
                                .on_click(|_, _, cx| cx.stop_propagation())
                                .child(image_body),
                        )
                        .child(
                            Button::new("viewer-next")
                                .icon(PandoraIcon::ChevronRight)
                                .secondary()
                                .disabled(!has_next)
                                .tooltip(t::instance::screenshots::next())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.navigate_viewer(1, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Render for InstanceScreenshotsSubpage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let screenshots_dir = self.screenshots_dir.clone();
        let entity = cx.entity().clone();

        let total_count = self.entries.len();
        let filtered_count = self.filtered_indices.len();
        let count_text: SharedString = if total_count == filtered_count {
            format!("{total_count}").into()
        } else {
            format!("{filtered_count} / {total_count}").into()
        };

        let header = h_flex()
            .w_full()
            .px_4()
            .pt_3()
            .pb_2()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_lg().font_medium().child(t::instance::screenshots::title()))
                    .when(self.loaded && total_count > 0, |this| {
                        this.child(
                            div()
                                .px_2()
                                .py_0p5()
                                .text_xs()
                                .rounded(theme.radius)
                                .bg(theme_surfaces::card_badge_bg(cx))
                                .text_color(theme.muted_foreground)
                                .child(count_text),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.0))
                    .max_w(px(320.0))
                    .child(Input::new(&self.search_state).small().cleanable(true)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .ml_auto()
                    .child(
                        Button::new("screenshots-refresh")
                            .small()
                            .icon(PandoraIcon::RefreshCcw)
                            .tooltip(t::instance::screenshots::refresh())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh_list(cx);
                            })),
                    )
                    .child(
                        Button::new("screenshots-open-folder")
                            .small()
                            .icon(PandoraIcon::FolderOpen)
                            .label(t::instance::screenshots::open_folder())
                            .on_click(move |_, window, cx| {
                                crate::open_folder(&screenshots_dir, window, cx);
                            }),
                    ),
            );

        let body: AnyElement = if !self.loaded {
            h_flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(Spinner::new())
                .child(t::instance::screenshots::loading())
                .into_any_element()
        } else if self.entries.is_empty() {
            let dir_for_empty = self.screenshots_dir.clone();
            v_flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(PandoraIcon::Camera),
                )
                .child(
                    div()
                        .text_lg()
                        .font_medium()
                        .child(t::instance::screenshots::empty_title()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .text_center()
                        .max_w(px(360.0))
                        .child(t::instance::screenshots::empty_body()),
                )
                .child(
                    Button::new("screenshots-empty-open")
                        .small()
                        .icon(PandoraIcon::FolderOpen)
                        .label(t::instance::screenshots::open_folder())
                        .on_click(move |_, window, cx| {
                            crate::open_folder(&dir_for_empty, window, cx);
                        }),
                )
                .into_any_element()
        } else if self.filtered_indices.is_empty() {
            v_flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .text_color(theme.muted_foreground)
                .child(PandoraIcon::Search)
                .child(div().text_sm().child(t::instance::screenshots::no_matches()))
                .into_any_element()
        } else {
            let columns = self.compute_columns();
            let row_count = self.filtered_indices.len().div_ceil(columns);

            let width_tracker = canvas(
                move |bounds, _, cx| {
                    let width = bounds.size.width.as_f32();
                    entity.update(cx, |this, cx| {
                        if (this.grid_width - width).abs() > 1.0 {
                            this.grid_width = width;
                            cx.notify();
                        }
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0();

            h_flex()
                .relative()
                .flex_1()
                .w_full()
                .min_h_0()
                .overflow_y_hidden()
                .child(width_tracker)
                .child(
                    uniform_list(
                        "screenshots-grid",
                        row_count,
                        cx.processor(Self::render_rows),
                    )
                    .size_full()
                    .track_scroll(&self.scroll_handle),
                )
                .child(
                    div()
                        .w_3()
                        .h_full()
                        .py_2()
                        .child(Scrollbar::vertical(&self.scroll_handle)),
                )
                .into_any_element()
        };

        let mut root = v_flex()
            .relative()
            .size_full()
            .min_h_0()
            .child(header)
            .child(body);

        if let Some(menu) = &self.context_menu {
            root = root.child(self.render_context_menu(menu, cx));
        }

        if let Some(viewer_idx) = self.viewer_index
            && let Some(viewer) = self.render_viewer(viewer_idx, cx)
        {
            root = root.child(viewer);
        }

        root
    }
}
