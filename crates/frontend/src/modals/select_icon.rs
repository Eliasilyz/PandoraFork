use std::sync::Arc;

use bridge::message::EmbeddedOrRaw;
use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    notification::{Notification, NotificationType},
    v_flex,
};
use parking_lot::RwLock;

use crate::icon::PandoraIcon;

pub fn open_select_icon(selected: Box<dyn FnOnce(EmbeddedOrRaw, &mut App)>, window: &mut Window, cx: &mut App) {
    let select_file_task = Arc::new(RwLock::new(Task::ready(())));
    let selected = Arc::new(RwLock::new(Some(selected)));
    crate::modals::open_dialog(window, cx, move |dialog, _, _| {
        let icons = ICONS.iter().enumerate().map(|(index, icon)| {
            let icon = *icon;
            Button::new(index)
                .success()
                .icon(Icon::default().path(icon))
                .with_size(px(64.0))
                .on_click({
                    let selected = selected.clone();
                    move |_, window, cx| {
                        if let Some(selected) = selected.write().take() {
                            (selected)(EmbeddedOrRaw::Embedded(icon.into()), cx);
                        }
                        window.close_dialog(cx);
                    }
                })
        });

        let grid = div().grid().grid_cols(6).w_full().max_h_128().gap_2().children(icons);

        let content = v_flex()
            .size_full()
            .gap_2()
            .child(
                Button::new("custom_icon")
                    .success()
                    .label(t::common::custom_icon())
                    .icon(PandoraIcon::File)
                    .on_click({
                        let selected = selected.clone();
                        let select_file_task = select_file_task.clone();
                        move |_, window, cx| {
                            let picker = native_dialog::DialogBuilder::file()
                                .set_title(t::instance::select_image_icon().to_string())
                                .add_filter(
                                    "Image files",
                                    &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico", "tif", "tiff", "svg"],
                                )
                                .open_single_file();
                            let picker_task = cx
                                .background_executor()
                                .spawn(async move { picker.show().map_err(|error| error.to_string()) });
                            let selected = selected.clone();
                            *select_file_task.write() = window.spawn(cx, async move |cx| {
                                let result = match picker_task.await {
                                    Ok(Some(path)) => crate::instance_icon::process_icon_file(&path),
                                    Ok(None) => return,
                                    Err(error) => Err(format!("Unable to open image picker: {error}")),
                                };
                                _ = cx.update(move |window, cx| match result {
                                    Ok(bytes) => {
                                        if let Some(selected) = selected.write().take() {
                                            (selected)(EmbeddedOrRaw::Raw(bytes), cx);
                                        }
                                        window.close_dialog(cx);
                                    },
                                    Err(error) => {
                                        let notification: Notification =
                                            (NotificationType::Error, SharedString::from(error)).into();
                                        window.push_notification(notification.autohide(false), cx);
                                    },
                                });
                            });
                        }
                    }),
            )
            .child(grid);

        dialog.title(t::instance::select_icon()).child(content)
    });
}

static ICONS: &[&'static str] = &[
    "icons/box.svg",
    "icons/swords.svg",
    "icons/camera.svg",
    "icons/brush.svg",
    "icons/house.svg",
    "icons/anvil.svg",
    "icons/archive.svg",
    "icons/asterisk.svg",
    "icons/award.svg",
    "icons/book.svg",
    "icons/bot.svg",
    "icons/briefcase.svg",
    "icons/bug.svg",
    "icons/building-2.svg",
    "icons/carrot.svg",
    "icons/cat.svg",
    "icons/compass.svg",
    "icons/cpu.svg",
    "icons/dollar-sign.svg",
    "icons/eye.svg",
    "icons/feather.svg",
    "icons/heart.svg",
    "icons/moon.svg",
    "icons/palette.svg",
    "icons/scroll.svg",
    "icons/square-terminal.svg",
    "icons/tree-pine.svg",
    "icons/wand-sparkles.svg",
    "icons/zap.svg",
];
