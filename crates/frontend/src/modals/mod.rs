pub mod accounts;
pub mod change_source;
pub mod change_version;
pub mod create_instance;
pub mod curseforge_install;
pub mod delete_instance;
pub mod duplicate_instance;
pub mod export_instance;
pub mod generic;
pub mod manual_curseforge_downloads;
pub mod modrinth_install;
pub mod move_instance_to_group;
pub mod select_icon;
pub mod server_dialog;
pub mod unzip_modpack;
pub mod update_prompt;
pub mod world_dialog;

pub fn style_dialog(dialog: gpui_component::dialog::Dialog, cx: &gpui::App) -> gpui_component::dialog::Dialog {
    crate::theme_surfaces::style_dialog(dialog, cx)
}

pub fn open_dialog<F>(window: &mut gpui::Window, cx: &mut gpui::App, build: F)
where
    F: Fn(gpui_component::dialog::Dialog, &mut gpui::Window, &mut gpui::App) -> gpui_component::dialog::Dialog
        + 'static,
{
    use gpui_component::WindowExt;
    window.open_dialog(cx, move |dialog, window, cx| {
        let dialog = build(dialog, window, cx);
        let dialog = crate::theme_surfaces::constrain_dialog_to_window(dialog, window);
        crate::theme_surfaces::style_dialog(dialog, cx)
    });
}
