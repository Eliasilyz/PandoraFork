use std::sync::Arc;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceContentID, InstanceContentSummary, InstanceID},
    message::MessageToBackend,
    source_lookup::{
        BulkSourceScanResponse, BulkUnknownModEntry, ModSourceCandidate, ModSourceLookupResponse,
        ModSourceUpdate, SourceMatchKind, SourcePlatform,
    },
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    dialog::Dialog,
    h_flex,
    input::{Input, InputEvent, InputState},
    notification::{Notification, NotificationType},
    spinner::Spinner,
    v_flex,
};
use schema::content::ContentSource;

use crate::icon::PandoraIcon;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceFilter {
    All,
    Modrinth,
    Curseforge,
}

struct ChangeSourceDialogState {
    instance_id: InstanceID,
    content_id: InstanceContentID,
    mod_hash: [u8; 20],
    display_name: SharedString,
    filename: SharedString,
    current_source: ContentSource,
    backend_handle: BackendHandle,

    loading: bool,
    response: Option<ModSourceLookupResponse>,
    selected_index: Option<usize>,
    filter: SourceFilter,

    search_input: Entity<InputState>,
    _search_sub: Subscription,
    _lookup_task: Option<Task<()>>,
}

impl ChangeSourceDialogState {
    fn new(
        instance_id: InstanceID,
        summary: &InstanceContentSummary,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let display_name: SharedString = summary
            .content_summary
            .name
            .clone()
            .unwrap_or_else(|| summary.filename.clone())
            .into();
        let filename: SharedString = summary.filename.clone().into();

        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search by mod name...")
        });

        let _search_sub = cx.subscribe_in(
            &search_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let text = input.read(cx).value().trim().to_string();
                    let query = (!text.is_empty()).then(|| Arc::<str>::from(text));
                    this.start_lookup(query, true, window, cx);
                }
            },
        );

        let mut state = Self {
            instance_id,
            content_id: summary.id,
            mod_hash: summary.content_summary.hash,
            display_name,
            filename,
            current_source: summary.content_source.clone(),
            backend_handle,
            loading: true,
            response: None,
            selected_index: None,
            filter: SourceFilter::All,
            search_input,
            _search_sub,
            _lookup_task: None,
        };

        state.start_lookup(None, false, window, cx);
        state
    }

    fn start_lookup(
        &mut self,
        custom_query: Option<Arc<str>>,
        force_refresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = true;
        self.selected_index = None;

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::LookupModSource {
            instance: self.instance_id,
            content_id: self.content_id,
            custom_query,
            force_refresh,
            result: tx,
        });

        let entity = cx.entity();
        self._lookup_task = Some(window.spawn(cx, async move |cx| {
            let result = rx.await;
            let _ = cx.update_window_entity(&entity, move |this, window, cx| {
                this.loading = false;
                match result {
                    Ok(response) => {
                        if let Some(used_query) = &response.used_query {
                            let current = this.search_input.read(cx).value();
                            if current.is_empty() {
                                this.search_input.update(cx, |input, cx| {
                                    input.set_value(&**used_query, window, cx);
                                });
                            }
                        }
                        // Preselect the first exact hash match automatically
                        this.selected_index = response
                            .candidates
                            .iter()
                            .position(|c| c.match_kind == SourceMatchKind::ExactHash);
                        if !response.curseforge_available && this.filter == SourceFilter::Curseforge {
                            this.filter = SourceFilter::All;
                        }
                        this.response = Some(response);
                    },
                    Err(_) => {
                        this.response = Some(ModSourceLookupResponse {
                            error: Some("Lookup was cancelled before finishing.".into()),
                            ..Default::default()
                        });
                    },
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn confirm_save(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected_idx) = self.selected_index else {
            return;
        };
        let Some(candidate) = self
            .response
            .as_ref()
            .and_then(|r| r.candidates.get(selected_idx))
        else {
            return;
        };

        let update = ModSourceUpdate {
            hash: self.mod_hash,
            source: candidate.to_content_source(),
            version_id: candidate.version_id.clone(),
            file_id: candidate.file_id,
        };

        self.backend_handle.send(MessageToBackend::SetModSources {
            instance: self.instance_id,
            updates: vec![update],
        });

        window.push_notification(
            Notification::new()
                .with_type(NotificationType::Success)
                .title(format!("Saved source: {}", candidate.name)),
            cx,
        );
        window.close_dialog(cx);
    }

    fn confirm_clear(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.backend_handle.send(MessageToBackend::SetModSources {
            instance: self.instance_id,
            updates: vec![ModSourceUpdate {
                hash: self.mod_hash,
                source: ContentSource::Manual,
                version_id: None,
                file_id: None,
            }],
        });
        window.push_notification(
            Notification::new()
                .with_type(NotificationType::Info)
                .title("Cleared mod source"),
            cx,
        );
        window.close_dialog(cx);
    }

    fn render(&mut self, dialog: Dialog, _window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let success = theme.success;
        let warning = theme.warning;
        let danger = theme.danger;
        let border = theme.border;
        let selection_bg = theme.selection.alpha(0.18);
        let selection_border = theme.selection;
        let badge_bg = crate::theme_surfaces::card_badge_bg(cx);

        let current_source_text = match &self.current_source {
            ContentSource::ModrinthProject { .. } | ContentSource::ModrinthUnknown => {
                "Current source: Modrinth"
            },
            ContentSource::CurseforgeProject { .. } => "Current source: CurseForge",
            ContentSource::Manual => "Current source: Unknown (installed manually)",
        };

        let cf_available = self
            .response
            .as_ref()
            .map(|r| r.curseforge_available)
            .unwrap_or(true);
        let cf_reason = self
            .response
            .as_ref()
            .and_then(|r| r.curseforge_unavailable_reason.clone());

        let search_row = h_flex()
            .gap_2()
            .w_full()
            .child(div().flex_1().min_w_0().child(Input::new(&self.search_input).small()))
            .child(
                Button::new("search_retry")
                    .small()
                    .icon(PandoraIcon::Search)
                    .label("Search")
                    .disabled(self.loading)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let text = this.search_input.read(cx).value().trim().to_string();
                        let query = (!text.is_empty()).then(|| Arc::<str>::from(text));
                        this.start_lookup(query, true, window, cx);
                    })),
            );

        let filter_row = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                Button::new("filter_all")
                    .small()
                    .compact()
                    .label("All")
                    .when(self.filter == SourceFilter::All, |b| b.primary())
                    .when(self.filter != SourceFilter::All, |b| b.outline())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.filter = SourceFilter::All;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("filter_mr")
                    .small()
                    .compact()
                    .label("Modrinth")
                    .when(self.filter == SourceFilter::Modrinth, |b| b.primary())
                    .when(self.filter != SourceFilter::Modrinth, |b| b.outline())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.filter = SourceFilter::Modrinth;
                        cx.notify();
                    })),
            )
            .when(cf_available, |this| {
                this.child(
                    Button::new("filter_cf")
                        .small()
                        .compact()
                        .label("CurseForge")
                        .when(self.filter == SourceFilter::Curseforge, |b| b.primary())
                        .when(self.filter != SourceFilter::Curseforge, |b| b.outline())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.filter = SourceFilter::Curseforge;
                            cx.notify();
                        })),
                )
            })
            .when_some(cf_reason, |this, reason| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(SharedString::from(reason)),
                )
            });

        let body_content = if self.loading {
            v_flex()
                .w_full()
                .h(px(220.0))
                .items_center()
                .justify_center()
                .gap_3()
                .child(Spinner::new().color(muted).with_size(px(28.0)))
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("Looking up this file and searching sources..."),
                )
                .into_any_element()
        } else if let Some(response) = &self.response {
            let filtered: Vec<(usize, &ModSourceCandidate)> = response
                .candidates
                .iter()
                .enumerate()
                .filter(|(_, c)| match self.filter {
                    SourceFilter::All => true,
                    SourceFilter::Modrinth => c.platform == SourcePlatform::Modrinth,
                    SourceFilter::Curseforge => c.platform == SourcePlatform::Curseforge,
                })
                .collect();

            let warnings = response.warnings.clone();
            let error = response.error.clone();

            let mut container = v_flex().gap_2().w_full();

            if let Some(err) = error && filtered.is_empty() {
                container = container.child(
                    v_flex()
                        .w_full()
                        .p_4()
                        .gap_2()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(danger.alpha(0.5))
                        .rounded(theme.radius)
                        .child(
                            div()
                                .text_sm()
                                .text_color(danger)
                                .child("Could not find a match right now"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(SharedString::from(err)),
                        )
                        .child(
                            Button::new("retry_after_err")
                                .small()
                                .icon(PandoraIcon::RefreshCcw)
                                .label("Retry")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let text = this.search_input.read(cx).value().trim().to_string();
                                    let query = (!text.is_empty()).then(|| Arc::<str>::from(text));
                                    this.start_lookup(query, true, window, cx);
                                })),
                        ),
                );
                container.into_any_element()
            } else {
                for warn in warnings {
                    container = container.child(
                        h_flex()
                            .gap_2()
                            .p_2()
                            .border_1()
                            .border_color(warning.alpha(0.5))
                            .rounded(theme.radius)
                            .text_xs()
                            .text_color(warning)
                            .child(PandoraIcon::TriangleAlert)
                            .child(div().flex_1().min_w_0().child(SharedString::from(warn))),
                    );
                }

                if filtered.is_empty() {
                    container = container.child(
                        v_flex()
                            .w_full()
                            .h(px(180.0))
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Nothing found"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Try searching with another name or switch the source filter."),
                            )
                            .child(
                                Button::new("retry_empty")
                                    .small()
                                    .icon(PandoraIcon::RefreshCcw)
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let text = this.search_input.read(cx).value().trim().to_string();
                                        let query = (!text.is_empty()).then(|| Arc::<str>::from(text));
                                        this.start_lookup(query, true, window, cx);
                                    })),
                            ),
                    );
                } else {
                    let mut list = v_flex()
                        .id("source-results-scroll")
                        .gap_2()
                        .w_full()
                        .max_h(px(300.0))
                        .overflow_y_scroll()
                        .pr_1();

                    for (idx, candidate) in filtered {
                        let is_selected = self.selected_index == Some(idx);
                        let icon = if let Some(icon_url) = &candidate.icon_url {
                            gpui::img(SharedUri::from(icon_url.clone()))
                        } else {
                            gpui::img(ImageSource::Resource(Resource::Embedded(
                                "images/default_mod.png".into(),
                            )))
                        };

                        let match_badge = if candidate.match_kind == SourceMatchKind::ExactHash {
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(theme.radius)
                                .bg(success.alpha(0.18))
                                .text_xs()
                                .text_color(success)
                                .child("Exact match")
                        } else {
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(theme.radius)
                                .bg(badge_bg)
                                .text_xs()
                                .text_color(muted)
                                .child("Possible match")
                        };

                        let compat_badge = if candidate.compatible {
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(theme.radius)
                                .bg(badge_bg)
                                .text_xs()
                                .text_color(muted)
                                .child("Compatible")
                        } else {
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(theme.radius)
                                .bg(warning.alpha(0.16))
                                .text_xs()
                                .text_color(warning)
                                .child("Other version")
                        };

                        let project_url = candidate.project_url.clone();
                        let row = h_flex()
                            .id(("source-cand", idx))
                            .w_full()
                            .gap_2p5()
                            .p_2()
                            .border_1()
                            .rounded(theme.radius)
                            .border_color(if is_selected { selection_border } else { border })
                            .when(is_selected, |this| this.bg(selection_bg))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_index = Some(idx);
                                cx.notify();
                            }))
                            .child(icon.size_10().min_w_10().min_h_10().rounded(theme.radius))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(SharedString::from(candidate.name.clone())),
                                            )
                                            .child(match_badge),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .flex_wrap()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(SharedString::from(candidate.author.clone()))
                                            .child("•")
                                            .child(candidate.platform.display_name())
                                            .child(compat_badge)
                                            .when(candidate.disabled_third_party_downloads, |this| {
                                                this.child(
                                                    div()
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded(theme.radius)
                                                        .bg(warning.alpha(0.16))
                                                        .text_color(warning)
                                                        .child("Manual download only"),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                Button::new(("open-proj", idx))
                                    .outline()
                                    .small()
                                    .icon(PandoraIcon::ExternalLink)
                                    .tooltip("Open project page")
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        cx.open_url(&project_url);
                                    }),
                            );

                        list = list.child(row);
                    }

                    container = container.child(list);
                }

                container.into_any_element()
            }
        } else {
            div().into_any_element()
        };

        let can_save = !self.loading
            && self
                .selected_index
                .and_then(|i| self.response.as_ref()?.candidates.get(i))
                .is_some();

        let has_existing_source = self.current_source.is_known();

        let content = v_flex()
            .gap_3()
            .w_full()
            .max_w(px(620.0))
            .child(
                v_flex()
                    .gap_0p5()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(self.display_name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .truncate()
                            .child(self.filename.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(current_source_text),
                    ),
            )
            .child(search_row)
            .child(filter_row)
            .child(body_content)
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Saving only updates the source link for this mod. Your jar file will not be changed or redownloaded."),
            );

        dialog
            .overlay_closable(true)
            .title("Change Mod Source")
            .child(content)
            .footer(
                h_flex()
                    .gap_2()
                    .w_full()
                    .when(has_existing_source, |this| {
                        this.child(
                            Button::new("clear_source")
                                .danger()
                                .outline()
                                .label("Clear source")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm_clear(window, cx);
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel_source")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("save_source")
                            .success()
                            .disabled(!can_save)
                            .label("Save source")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_save(window, cx);
                            })),
                    ),
            )
    }
}

pub fn open_single(
    instance_id: InstanceID,
    summary: &InstanceContentSummary,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let summary = summary.clone();
    let entity = cx.new(|cx| ChangeSourceDialogState::new(instance_id, &summary, backend_handle, window, cx));
    super::open_dialog(window, cx, move |dialog, window, cx| {
        entity.update(cx, |state, cx| state.render(dialog, window, cx))
    });
}

struct BulkScanDialogState {
    instance_id: InstanceID,
    backend_handle: BackendHandle,
    all_content: Arc<[InstanceContentSummary]>,

    loading: bool,
    response: Option<BulkSourceScanResponse>,
    _scan_task: Option<Task<()>>,
}

impl BulkScanDialogState {
    fn new(
        instance_id: InstanceID,
        all_content: Arc<[InstanceContentSummary]>,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut state = Self {
            instance_id,
            backend_handle,
            all_content,
            loading: true,
            response: None,
            _scan_task: None,
        };
        state.start_scan(window, cx);
        state
    }

    fn start_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle
            .send(MessageToBackend::ScanUnknownModSources {
                instance: self.instance_id,
                result: tx,
            });

        let entity = cx.entity();
        self._scan_task = Some(window.spawn(cx, async move |cx| {
            let result = rx.await;
            let _ = cx.update_window_entity(&entity, move |this, _, cx| {
                this.loading = false;
                this.response = Some(match result {
                    Ok(resp) => resp,
                    Err(_) => BulkSourceScanResponse {
                        error: Some("Scan was cancelled before finishing.".into()),
                        ..Default::default()
                    },
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_exact_matches(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(response) = &self.response else {
            return;
        };

        let updates: Vec<ModSourceUpdate> = response
            .entries
            .iter()
            .filter_map(|entry| {
                let candidate = entry.matched.as_ref()?;
                Some(ModSourceUpdate {
                    hash: entry.hash,
                    source: candidate.to_content_source(),
                    version_id: candidate.version_id.clone(),
                    file_id: candidate.file_id,
                })
            })
            .collect();

        if updates.is_empty() {
            return;
        }

        let count = updates.len();
        self.backend_handle.send(MessageToBackend::SetModSources {
            instance: self.instance_id,
            updates,
        });

        window.push_notification(
            Notification::new()
                .with_type(NotificationType::Success)
                .title(format!("Linked {count} mod(s) to their exact source")),
            cx,
        );
        window.close_dialog(cx);
    }

    fn open_manual_for(&self, entry: &BulkUnknownModEntry, window: &mut Window, cx: &mut App) {
        if let Some(summary) = self
            .all_content
            .iter()
            .find(|s| s.id == entry.content_id || s.filename_hash == entry.filename_hash)
        {
            open_single(self.instance_id, summary, self.backend_handle.clone(), window, cx);
        }
    }

    fn render(&mut self, dialog: Dialog, _window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let success = theme.success;
        let warning = theme.warning;
        let border = theme.border;

        let mut exact_count = 0usize;

        let body = if self.loading {
            v_flex()
                .w_full()
                .h(px(220.0))
                .items_center()
                .justify_center()
                .gap_3()
                .child(Spinner::new().color(muted).with_size(px(28.0)))
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("Scanning unknown mods..."),
                )
                .into_any_element()
        } else if let Some(response) = &self.response {
            let mut exact: Vec<&BulkUnknownModEntry> = Vec::new();
            let mut unmatched: Vec<&BulkUnknownModEntry> = Vec::new();

            for entry in &response.entries {
                if entry.matched.is_some() {
                    exact.push(entry);
                } else {
                    unmatched.push(entry);
                }
            }
            exact_count = exact.len();
            let unmatched_count = unmatched.len();

            let mut container = v_flex().gap_3().w_full();

            if let Some(reason) = &response.curseforge_unavailable_reason {
                container = container.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(SharedString::from(reason.clone())),
                );
            }

            for warn in &response.warnings {
                container = container.child(
                    h_flex()
                        .gap_2()
                        .p_2()
                        .border_1()
                        .border_color(warning.alpha(0.5))
                        .rounded(theme.radius)
                        .text_xs()
                        .text_color(warning)
                        .child(PandoraIcon::TriangleAlert)
                        .child(div().flex_1().min_w_0().child(SharedString::from(warn.clone()))),
                );
            }

            if response.entries.is_empty() {
                container = container.child(
                    v_flex()
                        .w_full()
                        .h(px(140.0))
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("All mods already have a source"))
                        .child(div().text_xs().text_color(muted).child("There are no unknown mods to scan in this instance.")),
                );
            } else {
                container = container.child(
                    div()
                        .text_sm()
                        .child(format!(
                            "Found {exact_count} exact match(es) and {unmatched_count} mod(s) needing manual review."
                        )),
                );

                let mut scroll = v_flex()
                    .id("bulk-scan-results")
                    .gap_2()
                    .max_h(px(300.0))
                    .overflow_y_scroll()
                    .pr_1();

                if !exact.is_empty() {
                    scroll = scroll.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(success)
                            .child(format!("Ready to link ({exact_count})")),
                    );
                    for entry in exact {
                        let matched = entry.matched.as_ref().unwrap();
                        scroll = scroll.child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .p_2()
                                .border_1()
                                .border_color(border)
                                .rounded(theme.radius)
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .truncate()
                                                .child(SharedString::from(entry.display_name.clone())),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .truncate()
                                                .child(format!("{} • {}", matched.name, matched.platform.display_name())),
                                        ),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(theme.radius)
                                        .bg(success.alpha(0.18))
                                        .text_xs()
                                        .text_color(success)
                                        .child("Exact match"),
                                ),
                        );
                    }
                }

                if !unmatched.is_empty() {
                    scroll = scroll.child(
                        div()
                            .mt_2()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(warning)
                            .child(format!("Needs manual review ({unmatched_count})")),
                    );
                    for (idx, entry) in unmatched.into_iter().enumerate() {
                        let entry_owned = entry.clone();
                        scroll = scroll.child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .p_2()
                                .border_1()
                                .border_color(border)
                                .rounded(theme.radius)
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .truncate()
                                                .child(SharedString::from(entry.display_name.clone())),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .truncate()
                                                .child(SharedString::from(entry.filename.clone())),
                                        ),
                                )
                                .child(
                                    Button::new(("manual-pick", idx))
                                        .small()
                                        .outline()
                                        .label("Choose source")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_manual_for(&entry_owned, window, cx);
                                        })),
                                ),
                        );
                    }
                }

                container = container.child(scroll);
            }

            container.into_any_element()
        } else {
            div().into_any_element()
        };

        let content = v_flex()
            .gap_3()
            .w_full()
            .max_w(px(620.0))
            .child(body)
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Linking only stores the source reference. No mod files will be deleted, replaced, or redownloaded."),
            );

        dialog
            .overlay_closable(true)
            .title("Scan Unknown Mods")
            .child(content)
            .footer(
                h_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        Button::new("bulk_rescan")
                            .outline()
                            .icon(PandoraIcon::RefreshCcw)
                            .label("Rescan")
                            .disabled(self.loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_scan(window, cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("bulk_close")
                            .label("Close")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .when(exact_count > 0 && !self.loading, |this| {
                        this.child(
                            Button::new("bulk_apply")
                                .success()
                                .label(format!("Link {exact_count} Exact Match(es)"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.apply_exact_matches(window, cx);
                                })),
                        )
                    }),
            )
    }
}

pub fn open_bulk(
    instance_id: InstanceID,
    all_content: Arc<[InstanceContentSummary]>,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let entity = cx.new(|cx| BulkScanDialogState::new(instance_id, all_content, backend_handle, window, cx));
    super::open_dialog(window, cx, move |dialog, window, cx| {
        entity.update(cx, |state, cx| state.render(dialog, window, cx))
    });
}
