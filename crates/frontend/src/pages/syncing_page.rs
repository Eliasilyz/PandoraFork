use std::{collections::HashSet, sync::Arc};

use bridge::{
    handle::BackendHandle,
    message::{MessageToBackend, SyncReport, SyncState},
    safe_path::SafePath,
};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    spinner::Spinner,
    v_flex,
    ActiveTheme as _,
    Disableable,
    Sizable,
};
use once_cell::sync::Lazy;
use rustc_hash::FxHashSet;

use crate::{entity::DataEntities, icon::PandoraIcon, pages::page::Page};

pub struct SyncingPage {
    backend_handle: BackendHandle,
    sync_state: Option<SyncState>,
    pending: FxHashSet<Arc<str>>,
    loading: FxHashSet<Arc<str>>,
    syncing_all: bool,
    show_options_keys: bool,
    show_status_details: bool,
    last_sync_message: Option<(bool, SharedString)>,
    custom_input_state: Entity<InputState>,
    _get_sync_state_task: Task<()>,
    _sync_all_task: Task<()>,
}

impl SyncingPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            backend_handle: data.backend_handle.clone(),
            sync_state: None,
            pending: FxHashSet::default(),
            loading: FxHashSet::default(),
            syncing_all: false,
            show_options_keys: false,
            show_status_details: false,
            last_sync_message: None,
            custom_input_state: cx.new(|cx| InputState::new(window, cx)),
            _get_sync_state_task: Task::ready(()),
            _sync_all_task: Task::ready(()),
        };

        page.update_sync_state(cx);

        page
    }
}

fn format_sync_report(report: &SyncReport) -> (bool, SharedString) {
    let mut parts = Vec::new();
    let has_issues = !report.errors.is_empty()
        || !report.skipped_conflicts.is_empty()
        || !report.skipped_running.is_empty();

    if report.merged_options > 0
        || report.merged_servers > 0
        || report.linked_folders > 0
        || report.synced_files > 0
        || report.unlinked_folders > 0
        || report.unlinked_files > 0
    {
        let mut actions = Vec::new();
        if report.merged_options > 0 {
            actions.push(format!("{} options update(s)", report.merged_options));
        }
        if report.merged_servers > 0 {
            actions.push(format!("{} server list update(s)", report.merged_servers));
        }
        if report.linked_folders > 0 {
            actions.push(format!("{} folder(s) linked", report.linked_folders));
        }
        if report.synced_files > 0 {
            actions.push(format!("{} file(s) synced", report.synced_files));
        }
        if report.unlinked_folders > 0 {
            actions.push(format!("{} old folder link(s) removed", report.unlinked_folders));
        }
        if report.unlinked_files > 0 {
            actions.push(format!("{} legacy file link(s) migrated", report.unlinked_files));
        }
        parts.push(format!("Synced: {}.", actions.join(", ")));
    } else if !has_issues && report.backed_up_files.is_empty() {
        parts.push("All instances are already in sync.".to_string());
    }

    if !report.backed_up_files.is_empty() {
        parts.push(format!(
            "Backed up {} file(s).",
            report.backed_up_files.len(),
        ));
    }
    if !report.skipped_running.is_empty() {
        parts.push(format!(
            "Skipped running instance(s): {}.",
            report.skipped_running.join(", ")
        ));
    }
    if !report.skipped_conflicts.is_empty() {
        parts.push(format!(
            "Skipped {} conflict(s): {}.",
            report.skipped_conflicts.len(),
            report.skipped_conflicts.join("; ")
        ));
    }
    if !report.errors.is_empty() {
        parts.push(format!(
            "Errors ({}): {}.",
            report.errors.len(),
            report.errors.join("; ")
        ));
    }

    (has_issues, parts.join(" ").into())
}

impl SyncingPage {
    pub fn update_sync_state(&mut self, cx: &mut Context<Self>) {
        let (send, recv) = tokio::sync::oneshot::channel();
        self._get_sync_state_task = cx.spawn(async move |page, cx| {
            let Ok(result): Result<SyncState, _> = recv.await else {
                return;
            };
            let _ = page.update(cx, move |page, cx| {
                page.loading.retain(|loading| !page.pending.contains(loading));
                page.pending = FxHashSet::default();
                page.sync_state = Some(result);
                cx.notify();

                if !page.loading.is_empty() {
                    page.pending = page.loading.clone();
                    page.update_sync_state(cx);
                }
            });
        });

        self.backend_handle.send(MessageToBackend::GetSyncState {
            channel: send,
        });
    }

    pub fn sync_all_now(&mut self, repair: bool, cx: &mut Context<Self>) {
        if self.syncing_all {
            return;
        }
        self.syncing_all = true;
        self.last_sync_message = None;
        cx.notify();

        let (send, recv) = tokio::sync::oneshot::channel();
        self._sync_all_task = cx.spawn(async move |page, cx| {
            let Ok(report): Result<SyncReport, _> = recv.await else {
                let _ = page.update(cx, |page, cx| {
                    page.syncing_all = false;
                    page.last_sync_message = Some((true, "Sync failed: backend channel closed.".into()));
                    cx.notify();
                });
                return;
            };
            let _ = page.update(cx, move |page, cx| {
                page.syncing_all = false;
                page.last_sync_message = Some(format_sync_report(&report));
                page.update_sync_state(cx);
                cx.notify();
            });
        });

        if repair {
            self.backend_handle.send(MessageToBackend::RepairSync {
                channel: send,
            });
        } else {
            self.backend_handle.send(MessageToBackend::SyncAllNow {
                channel: send,
            });
        }
    }

    pub fn create_entry(
        &self,
        sync_state: &SyncState,
        name: Arc<str>,
        is_file: bool,
        label: SharedString,
        warning: Hsla,
        info: Hsla,
        muted: Hsla,
        cx: &mut Context<Self>,
    ) -> Div {
        let synced_count;
        let cannot_sync_count;
        let enabled;
        let mechanism;
        let not_synced_instances: &[Arc<str>];
        let cannot_sync_reasons: &[(Arc<str>, Arc<str>)];
        let instance_statuses;
        if let Some(sync_target_state) = sync_state.targets.get(&name)
            && sync_target_state.is_file == is_file
        {
            synced_count = sync_target_state.sync_count;
            cannot_sync_count = sync_target_state.cannot_sync_count;
            enabled = sync_target_state.enabled;
            mechanism = sync_target_state.mechanism.as_ref();
            not_synced_instances = &sync_target_state.not_synced_instances;
            cannot_sync_reasons = &sync_target_state.cannot_sync_reasons;
            instance_statuses = sync_target_state.instance_statuses.as_slice();
        } else {
            synced_count = 0;
            cannot_sync_count = 0;
            enabled = false;
            mechanism = if is_file { "copy" } else { "link" };
            not_synced_instances = &[];
            cannot_sync_reasons = &[];
            instance_statuses = &[];
        }
        let disabled = !enabled && cannot_sync_count > 0;
        let is_loading = self.loading.contains(&name);

        let disable_tooltip = t::instance::sync::already_exists(cannot_sync_count, &name);
        let backend_handle = self.backend_handle.clone();
        let target_name = name.clone();
        let checkbox = Checkbox::new(name.clone())
            .label(label)
            .disabled(disabled)
            .checked(enabled)
            .when(disabled, |this| this.tooltip(disable_tooltip))
            .on_click(cx.listener(move |page, value, _, cx| {
                backend_handle.send(MessageToBackend::SetSyncing {
                    target: target_name.clone(),
                    is_file,
                    value: *value,
                });

                page.loading.insert(target_name.clone());
                if page.pending.is_empty() {
                    page.pending.insert(target_name.clone());
                    page.update_sync_state(cx);
                }
            }));

        let mut base = h_flex().line_height(relative(1.0)).gap_2p5().child(checkbox);

        if is_loading {
            base = base.child(Spinner::new());
        } else {
            if enabled {
                base = base.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("[{}]", mechanism)),
                );
                base = base.child(
                    h_flex()
                        .gap_1()
                        .flex_shrink(1.0)
                        .text_color(info)
                        .child(t::instance::sync::folders_count(synced_count, sync_state.total_count)),
                );
            }
            if enabled && !not_synced_instances.is_empty() {
                let not_synced_tooltip = instance_statuses
                    .iter()
                    .filter(|s| s.status.as_ref() != "Synced")
                    .map(|s| match &s.reason {
                        Some(r) => format!("{} — {} ({})", s.name, s.status, r),
                        None => format!("{} — {}", s.name, s.status),
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let label = if not_synced_instances.len() <= 2 {
                    format!("Out of sync: {}", not_synced_instances.join(", "))
                } else {
                    format!("{} out of sync", not_synced_instances.len())
                };
                let not_synced_id = format!("not_synced_warning_{}", name);
                base = base.child(
                    Button::new(not_synced_id)
                        .text()
                        .text_color(warning)
                        .compact()
                        .icon(PandoraIcon::TriangleAlert)
                        .label(label)
                        .tooltip(not_synced_tooltip),
                );
            }
            if enabled && cannot_sync_count > 0 {
                let cannot_sync_tooltip = if !cannot_sync_reasons.is_empty() {
                    let details = cannot_sync_reasons
                        .iter()
                        .map(|(inst, reason)| format!("{} — {}", inst, reason))
                        .collect::<Vec<_>>()
                        .join("\n");
                    format!("{}\n{}", t::instance::sync::unable_instances_tooltip(), details)
                } else if let Some(sync_target_state) = sync_state.targets.get(&name) {
                    format!(
                        "{}\n{}",
                        t::instance::sync::unable_instances_tooltip(),
                        sync_target_state.cannot_sync_instances.join("\n")
                    )
                } else {
                    t::instance::sync::unable_instances_tooltip().to_string()
                };
                let warning_id = format!("cannot_sync_warning_{}", name);

                base = base.child(
                    Button::new(warning_id)
                        .text()
                        .text_color(warning)
                        .compact()
                        .icon(PandoraIcon::TriangleAlert)
                        .label(t::instance::sync::unable_count(cannot_sync_count, sync_state.total_count))
                        .tooltip(cannot_sync_tooltip),
                );
            }
        }

        let mut wrapper = v_flex().gap_1().child(base);

        if self.show_status_details && enabled && !instance_statuses.is_empty() {
            let mut details = v_flex().pl_6().gap_0p5();
            for st in instance_statuses {
                let color = match st.status.as_ref() {
                    "Synced" => info,
                    "Override" => muted,
                    _ => warning,
                };
                let text = match &st.reason {
                    Some(reason) => format!("{}: {} — {}", st.name, st.status, reason),
                    None => format!("{}: {}", st.name, st.status),
                };
                details = details.child(div().text_xs().text_color(color).child(text));
            }
            wrapper = wrapper.child(details);
        }

        wrapper
    }
}

impl Page for SyncingPage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for SyncingPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(sync_state) = &self.sync_state else {
            return v_flex()
                .size_full()
                .p_3()
                .gap_3()
                .child(t::instance::sync::description())
                .child(Spinner::new().with_size(gpui_component::Size::Large));
        };

        let sync_folder = sync_state.sync_folder.clone();
        let warning = cx.theme().red;
        let info = cx.theme().blue;
        let muted = cx.theme().muted_foreground;

        let mut content = v_flex()
            .size_full()
            .p_3()
            .gap_3()
            .items_start()
            .child(t::instance::sync::description())
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("open")
                            .info()
                            .icon(PandoraIcon::FolderOpen)
                            .label(t::instance::sync::open_folder())
                            .on_click(move |_, window, cx| {
                                crate::open_folder(&sync_folder, window, cx);
                            }),
                    )
                    .child(
                        Button::new("sync_all_now")
                            .icon(PandoraIcon::RefreshCcw)
                            .label("Sync all instances now")
                            .disabled(self.syncing_all)
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.sync_all_now(false, cx);
                            })),
                    )
                    .child(
                        Button::new("repair_sync")
                            .icon(PandoraIcon::SlidersVertical)
                            .label("Repair")
                            .disabled(self.syncing_all)
                            .tooltip("Re-merge shared files, repair broken folder links, and migrate legacy links safely")
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.sync_all_now(true, cx);
                            })),
                    )
                    .child(
                        Button::new("toggle_status_details")
                            .compact()
                            .label(if self.show_status_details { "Hide details" } else { "Show per-instance status" })
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.show_status_details = !page.show_status_details;
                                cx.notify();
                            })),
                    )
                    .when(self.syncing_all, |this| this.child(Spinner::new())),
            );

        if let Some((has_issues, message)) = &self.last_sync_message {
            let color = if *has_issues { warning } else { info };
            content = content.child(div().text_sm().text_color(color).child(message.clone()));
        }

        let options_enabled = sync_state
            .targets
            .get("options.txt")
            .is_some_and(|s| s.enabled);

        content = content
            .child(div().w_full().border_b_1().border_color(cx.theme().border).text_lg().child(t::instance::sync::files()))
            .child(self.create_entry(sync_state, "options.txt".into(), true, t::instance::sync::targets::options().into(), warning, info, muted, cx));

        if options_enabled && !sync_state.options_keys.is_empty() {
            let mut options_panel = v_flex().pl_6().gap_1().child(
                Button::new("toggle_options_keys")
                    .compact()
                    .label(if self.show_options_keys {
                        "Hide individual game options"
                    } else {
                        "Manage synced game options..."
                    })
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.show_options_keys = !page.show_options_keys;
                        cx.notify();
                    })),
            );

            if self.show_options_keys {
                options_panel = options_panel.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Machine-specific options (window size, GUI scale, language, etc.) are excluded by default unless you enable them."),
                );
                for (key, is_synced, is_default_excluded) in &sync_state.options_keys {
                    let key_clone = key.clone();
                    let label = if *is_default_excluded {
                        format!("{} (machine-specific default: excluded)", key)
                    } else {
                        key.to_string()
                    };
                    let backend_handle = self.backend_handle.clone();
                    options_panel = options_panel.child(
                        Checkbox::new(format!("opt_key_{}", key))
                            .label(label)
                            .checked(*is_synced)
                            .on_click(cx.listener(move |page, value, _, cx| {
                                backend_handle.send(MessageToBackend::SetOptionKeySync {
                                    key: key_clone.clone(),
                                    sync: *value,
                                });
                                page.update_sync_state(cx);
                            })),
                    );
                }
            }
            content = content.child(options_panel);
        }

        content = content
            .child(self.create_entry(sync_state, "servers.dat".into(), true, t::instance::sync::targets::servers().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "command_history.txt".into(), true, t::instance::sync::targets::commands().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "hotbar.nbt".into(), true, t::instance::sync::targets::hotbars().into(), warning, info, muted, cx))
            .child(div().w_full().border_b_1().border_color(cx.theme().border).text_lg().child(t::instance::sync::folders()))
            .child(self.create_entry(sync_state, "saves".into(), false, t::instance::sync::targets::saves().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "config".into(), false, t::instance::sync::targets::config().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "screenshots".into(), false, t::instance::sync::targets::screenshots().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "resourcepacks".into(), false, t::instance::sync::targets::resourcepacks().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "downloads".into(), false, t::instance::sync::targets::downloads().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "shaderpacks".into(), false, t::instance::sync::targets::shaderpacks().into(), warning, info, muted, cx))
            .child(div().w_full().border_b_1().border_color(cx.theme().border).text_lg().child(t::instance::sync::mods()))
            .child(self.create_entry(sync_state, "flashback".into(), false, t::instance::sync::targets::flashback().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "Distant_Horizons_server_data".into(), false, t::instance::sync::targets::dh().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, ".voxy".into(), false, t::instance::sync::targets::voxy().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "xaero".into(), false, t::instance::sync::targets::xaero().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "journeymap".into(), false, t::instance::sync::targets::journeymap().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, ".bobby".into(), false, t::instance::sync::targets::bobby().into(), warning, info, muted, cx))
            .child(self.create_entry(sync_state, "schematics".into(), false, t::instance::sync::targets::litematic().into(), warning, info, muted, cx))
            .child(div().w_full().border_b_1().border_color(cx.theme().border).text_lg().child(t::instance::sync::custom()))
            .children(sync_state.targets.iter().filter_map(|(name, state)| {
                if !state.enabled || NAMED_SYNC_TARGETS.contains(&**name) {
                    return None;
                }
                let label = if state.is_file {
                    t::instance::sync::sync_name_file(&name)
                } else {
                    t::instance::sync::sync_name_folder(&name)
                };
                Some(self.create_entry(sync_state, name.clone(), state.is_file, label.into(), warning, info, muted, cx))
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(Input::new(&self.custom_input_state).max_w_128())
                    .child(
                        Button::new("custom_file")
                            .label(t::instance::sync::sync_file())
                            .on_click(cx.listener(|page, _, window, cx| {
                                let input = page.custom_input_state.read(cx).value();
                                let input = input.as_str().trim_ascii();
                                if SafePath::new(input).is_some() {
                                    let name: Arc<str> = input.into();
                                    page.backend_handle.send(MessageToBackend::SetSyncing {
                                        target: name.clone(),
                                        is_file: true,
                                        value: true,
                                    });

                                    page.loading.insert(name.clone());
                                    if page.pending.is_empty() {
                                        page.pending.insert(name.clone());
                                        page.update_sync_state(cx);
                                    }

                                    page.custom_input_state.update(cx, |state, cx| state.set_value("", window, cx));
                                }
                            })),
                    )
                    .child(
                        Button::new("custom_folder")
                            .label(t::instance::sync::sync_folder())
                            .on_click(cx.listener(|page, _, window, cx| {
                                let input = page.custom_input_state.read(cx).value();
                                let input = input.as_str().trim_ascii();
                                if SafePath::new(input).is_some() {
                                    let name: Arc<str> = input.into();
                                    page.backend_handle.send(MessageToBackend::SetSyncing {
                                        target: name.clone(),
                                        is_file: false,
                                        value: true,
                                    });

                                    page.loading.insert(name.clone());
                                    if page.pending.is_empty() {
                                        page.pending.insert(name.clone());
                                        page.update_sync_state(cx);
                                    }

                                    page.custom_input_state.update(cx, |state, cx| state.set_value("", window, cx));
                                }
                            })),
                    ),
            );

        content
    }
}

static NAMED_SYNC_TARGETS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    HashSet::from([
        "options.txt",
        "servers.dat",
        "command_history.txt",
        "hotbar.nbt",
        "saves",
        "config",
        "screenshots",
        "resourcepacks",
        "downloads",
        "shaderpacks",
        "flashback",
        "Distant_Horizons_server_data",
        ".voxy",
        "xaero",
        "journeymap",
        ".bobby",
        "schematics",
    ])
});
