use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

use bridge::{
    handle::BackendHandle,
    instance::{
        DEFAULT_SERVER_NAME, InstanceID, InstanceServerSummary, format_normalized_server_address,
        normalize_server_name, parse_server_address,
    },
    message::MessageToBackend,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Selectable, WindowExt,
    button::{Button, ButtonGroup, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use parking_lot::Mutex;

const PACKS_PROMPT: u8 = 0;
const PACKS_ENABLED: u8 = 1;
const PACKS_DISABLED: u8 = 2;

fn packs_to_option(val: u8) -> Option<bool> {
    match val {
        PACKS_ENABLED => Some(true),
        PACKS_DISABLED => Some(false),
        _ => None,
    }
}

fn option_to_packs(val: Option<bool>) -> u8 {
    match val {
        Some(true) => PACKS_ENABLED,
        Some(false) => PACKS_DISABLED,
        None => PACKS_PROMPT,
    }
}

pub fn open_add_server_dialog(
    instance_id: InstanceID,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    open_server_form_dialog(
        instance_id,
        None,
        "",
        "",
        None,
        backend_handle,
        window,
        cx,
    );
}

pub fn open_edit_server_dialog(
    instance_id: InstanceID,
    server: InstanceServerSummary,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    open_server_form_dialog(
        instance_id,
        Some(server.nbt_index),
        &server.name,
        &server.ip,
        server.accept_textures,
        backend_handle,
        window,
        cx,
    );
}

fn open_server_form_dialog(
    instance_id: InstanceID,
    edit_index: Option<usize>,
    initial_name: &str,
    initial_ip: &str,
    initial_accept_textures: Option<bool>,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let title: SharedString = if edit_index.is_some() {
        "Edit Server".into()
    } else {
        "Add Server".into()
    };
    let submit_label: SharedString = if edit_index.is_some() {
        "Save".into()
    } else {
        "Add Server".into()
    };

    let name_input = cx.new(|cx| {
        let mut state = InputState::new(window, cx).placeholder(DEFAULT_SERVER_NAME);
        if !initial_name.is_empty() {
            state.set_value(initial_name, window, cx);
        }
        state
    });

    let ip_input = cx.new(|cx| {
        let mut state = InputState::new(window, cx).placeholder("play.example.com or [::1]:25565");
        if !initial_ip.is_empty() {
            state.set_value(initial_ip, window, cx);
        }
        state
    });

    let ip_error: Arc<Mutex<Option<SharedString>>> = Arc::new(Mutex::new(None));
    let accept_textures = Arc::new(AtomicU8::new(option_to_packs(initial_accept_textures)));

    let ip_error_sub = ip_error.clone();
    let _ip_subscription = cx.subscribe(&ip_input, move |state, event: &InputEvent, cx| {
        if let InputEvent::Change = event {
            let value = state.read(cx).value();
            if value.trim().is_empty() {
                *ip_error_sub.lock() = None;
            } else {
                *ip_error_sub.lock() = parse_server_address(&value).err().map(SharedString::from);
            }
        }
    });

    ip_input.update(cx, |state, cx| {
        state.focus(window, cx);
    });

    let backend_for_submit = backend_handle.clone();
    let name_for_submit = name_input.clone();
    let ip_for_submit = ip_input.clone();
    let ip_error_for_submit = ip_error.clone();
    let accept_for_submit = accept_textures.clone();

    crate::modals::open_dialog(window, cx, move |dialog, _, cx| {
        let _ = &_ip_subscription;

        let current_error = ip_error.lock().clone();
        let current_packs = accept_textures.load(Ordering::Relaxed);
        let theme = cx.theme();

        let submit_action = {
            let backend = backend_for_submit.clone();
            let name_input = name_for_submit.clone();
            let ip_input = ip_for_submit.clone();
            let ip_error = ip_error_for_submit.clone();
            let accept_textures = accept_for_submit.clone();
            move |window: &mut Window, cx: &mut App| -> bool {
                let raw_ip = ip_input.read(cx).value();
                let normalized_ip = match format_normalized_server_address(&raw_ip) {
                    Ok(ip) => ip,
                    Err(err) => {
                        *ip_error.lock() = Some(err.into());
                        ip_input.update(cx, |state, cx| state.focus(window, cx));
                        return false;
                    },
                };
                let raw_name = name_input.read(cx).value();
                let normalized_name = normalize_server_name(&raw_name);
                let accept = packs_to_option(accept_textures.load(Ordering::Relaxed));

                let msg = match edit_index {
                    Some(index) => MessageToBackend::EditServer {
                        id: instance_id,
                        index,
                        name: normalized_name.into(),
                        ip: normalized_ip.into(),
                        accept_textures: accept,
                    },
                    None => MessageToBackend::AddServer {
                        id: instance_id,
                        name: normalized_name.into(),
                        ip: normalized_ip.into(),
                        accept_textures: accept,
                    },
                };
                backend.send(msg);
                true
            }
        };

        let packs_group = ButtonGroup::new("server_resource_packs")
            .child(
                Button::new("packs_prompt")
                    .label("Prompt")
                    .selected(current_packs == PACKS_PROMPT)
                    .on_click({
                        let accept_textures = accept_textures.clone();
                        move |_, _, _| {
                            accept_textures.store(PACKS_PROMPT, Ordering::Relaxed);
                        }
                    }),
            )
            .child(
                Button::new("packs_enabled")
                    .label("Enabled")
                    .selected(current_packs == PACKS_ENABLED)
                    .on_click({
                        let accept_textures = accept_textures.clone();
                        move |_, _, _| {
                            accept_textures.store(PACKS_ENABLED, Ordering::Relaxed);
                        }
                    }),
            )
            .child(
                Button::new("packs_disabled")
                    .label("Disabled")
                    .selected(current_packs == PACKS_DISABLED)
                    .on_click({
                        let accept_textures = accept_textures.clone();
                        move |_, _, _| {
                            accept_textures.store(PACKS_DISABLED, Ordering::Relaxed);
                        }
                    }),
            );

        let content = v_flex()
            .gap_3()
            .w_full()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Server Name (optional — defaults to \"Minecraft Server\")"),
                    )
                    .child(Input::new(&name_input)),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Server Address"),
                    )
                    .child(
                        Input::new(&ip_input).when(current_error.is_some(), |this| {
                            this.border_color(theme.danger)
                        }),
                    )
                    .when_some(current_error, |this, err| {
                        this.child(div().text_xs().text_color(theme.danger).child(err))
                    }),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Server Resource Packs"),
                    )
                    .child(packs_group),
            );

        let on_ok = submit_action.clone();
        dialog
            .title(title.clone())
            .overlay_closable(false)
            .child(content)
            .on_ok(move |_, window, cx| on_ok(window, cx))
            .footer(
                h_flex()
                    .gap_2()
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("cancel_server")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("save_server")
                            .primary()
                            .label(submit_label.clone())
                            .on_click(move |_, window, cx| {
                                if submit_action(window, cx) {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
    });
}

pub fn open_delete_server_dialog(
    instance_id: InstanceID,
    nbt_index: usize,
    server_name: SharedString,
    server_ip: SharedString,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let title: SharedString = format!("Delete \"{server_name}\"?").into();
    let body: SharedString = format!(
        "Remove \"{server_name}\" ({server_ip}) from this instance's server list? A backup of servers.dat is kept as servers.dat.bak before the first edit."
    )
    .into();

    crate::modals::open_dialog(window, cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let backend = backend_handle.clone();
        dialog
            .title(title.clone())
            .overlay_closable(false)
            .child(
                div()
                    .line_height(rems(1.3))
                    .text_color(theme.foreground)
                    .child(body.clone()),
            )
            .footer(
                h_flex()
                    .gap_2()
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("cancel_delete_server")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("confirm_delete_server")
                            .danger()
                            .label("Delete Server")
                            .on_click(move |_, window, cx| {
                                backend.send(MessageToBackend::DeleteServer {
                                    id: instance_id,
                                    index: nbt_index,
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
