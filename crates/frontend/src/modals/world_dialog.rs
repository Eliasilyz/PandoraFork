use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, supports_trash},
    message::MessageToBackend,
    safe_path::SafePath,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    v_flex,
};

use crate::icon::PandoraIcon;

pub fn open_rename_world_dialog(
    instance_id: InstanceID,
    relative_path: SafePath,
    current_name: SharedString,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let title: SharedString = format!("Rename \"{current_name}\"").into();
    let input_state = cx.new(|cx| {
        let mut state = InputState::new(window, cx).placeholder("World name");
        state.set_value(&current_name, window, cx);
        state
    });

    input_state.update(cx, |state, cx| {
        state.focus(window, cx);
    });

    let backend_for_ok = backend_handle.clone();
    let rel_for_ok = relative_path.clone();
    let input_for_ok = input_state.clone();

    crate::modals::open_dialog(window, cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let current_value = input_state.read(cx).value();
        let valid = !current_value.trim().is_empty();

        let do_rename = {
            let backend = backend_for_ok.clone();
            let rel = rel_for_ok.clone();
            let input = input_for_ok.clone();
            move |cx: &mut App| -> bool {
                let value = input.read(cx).value();
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    return false;
                }
                backend.send(MessageToBackend::RenameWorld {
                    id: instance_id,
                    relative_path: rel.clone(),
                    new_name: trimmed.to_string().into(),
                });
                true
            }
        };

        let on_ok = do_rename.clone();
        dialog
            .title(title.clone())
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Updates the world's display name in level.dat without renaming the folder."),
                    )
                    .child(
                        Input::new(&input_state)
                            .when(!valid, |this| this.border_color(theme.danger)),
                    )
                    .when(!valid, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.danger)
                                .child("World name cannot be empty."),
                        )
                    }),
            )
            .on_ok(move |_, _, cx| on_ok(cx))
            .footer(
                h_flex()
                    .gap_2()
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("cancel_rename_world")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("confirm_rename_world")
                            .primary()
                            .disabled(!valid)
                            .label("Rename")
                            .on_click(move |_, window, cx| {
                                if do_rename(cx) {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
    });
}

pub fn open_delete_world_dialog(
    instance_id: InstanceID,
    relative_path: SafePath,
    world_name: SharedString,
    folder_name: SharedString,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let can_trash = supports_trash();
    let title: SharedString = format!("Delete \"{world_name}\"?").into();

    crate::modals::open_dialog(window, cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let backend = backend_handle.clone();
        let rel = relative_path.clone();

        let body = if can_trash {
            v_flex()
                .gap_2()
                .child(
                    div()
                        .line_height(rems(1.3))
                        .child(format!(
                            "Move the world \"{world_name}\" (folder \"{folder_name}\") to the system recycle bin / trash?"
                        )),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("You can restore it from the recycle bin / trash if needed."),
                )
        } else {
            v_flex()
                .gap_2()
                .child(
                    div()
                        .line_height(rems(1.3))
                        .text_color(theme.danger)
                        .child(format!(
                            "Warning: Trash is not available on this system. Deleting \"{world_name}\" (folder \"{folder_name}\") is PERMANENT and cannot be undone!"
                        )),
                )
        };

        let confirm_label: SharedString = if can_trash {
            "Move to Trash".into()
        } else {
            "Delete Permanently".into()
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
                        Button::new("cancel_delete_world")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("confirm_delete_world")
                            .danger()
                            .label(confirm_label)
                            .on_click(move |_, window, cx| {
                                backend.send(MessageToBackend::DeleteWorld {
                                    id: instance_id,
                                    relative_path: rel.clone(),
                                    move_to_trash: can_trash,
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

pub fn open_import_world_dialog(
    instance_id: InstanceID,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    crate::modals::open_dialog(window, cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let backend_folder = backend_handle.clone();
        let backend_zip = backend_handle.clone();

        dialog
            .title("Import World")
            .child(
                v_flex()
                    .gap_3()
                    .w_full()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Choose a Minecraft world folder or a .zip archive. Duplicate folder names are automatically renamed."),
                    )
                    .child(
                        Button::new("import_world_folder")
                            .w_full()
                            .icon(PandoraIcon::FolderOpen)
                            .label("Import from Folder...")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let receiver = cx.prompt_for_paths(PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some("Select World Folder".into()),
                                });
                                let backend = backend_folder.clone();
                                cx.spawn(async move |_| {
                                    let Ok(Ok(Some(mut paths))) = receiver.await else {
                                        return;
                                    };
                                    if let Some(path) = paths.pop() {
                                        backend.send(MessageToBackend::ImportWorld {
                                            id: instance_id,
                                            source: path,
                                        });
                                    }
                                })
                                .detach();
                            }),
                    )
                    .child(
                        Button::new("import_world_zip")
                            .w_full()
                            .icon(PandoraIcon::Archive)
                            .label("Import from Zip File...")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let receiver = cx.prompt_for_paths(PathPromptOptions {
                                    files: true,
                                    directories: false,
                                    multiple: false,
                                    prompt: Some("Select World Zip File".into()),
                                });
                                let backend = backend_zip.clone();
                                cx.spawn(async move |_| {
                                    let Ok(Ok(Some(mut paths))) = receiver.await else {
                                        return;
                                    };
                                    if let Some(path) = paths.pop() {
                                        backend.send(MessageToBackend::ImportWorld {
                                            id: instance_id,
                                            source: path,
                                        });
                                    }
                                })
                                .detach();
                            }),
                    ),
            )
    });
}
