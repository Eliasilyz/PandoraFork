use std::rc::Rc;

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, IndexPath, Sizable, ThemeRegistry,
    button::{Button, ButtonVariants},
    color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState},
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    slider::{Slider, SliderEvent, SliderState, SliderValue},
    switch::Switch,
    v_flex,
};
use strum::IntoEnumIterator;

use crate::{
    background::{self, MediaKind},
    component::named_dropdown::{
        DropdownName, NamedDropdown, NamedDropdownItem, SearchableNamedDropdown,
    },
    entity::DataEntities,
    icon::PandoraIcon,
    interface_config::{BackgroundFitMode, InterfaceConfig, SidebarInstancesMode, SurfaceKind},
    settings::{SettingGroup, SettingItem, SettingItemWidget, SettingPage},
    theme_surfaces::{SurfaceTheme, hsla_to_rgb_u32, rgb_u32_to_hsla},
};

struct AppearanceControls {
    selected_surface: SurfaceKind,
    fit_dropdown: Entity<SelectState<NamedDropdown<BackgroundFitMode>>>,
    pos_x_slider: Entity<SliderState>,
    pos_y_slider: Entity<SliderState>,
    bg_opacity_slider: Entity<SliderState>,
    bg_blur_slider: Entity<SliderState>,
    dim_color_picker: Entity<ColorPickerState>,
    dim_strength_slider: Entity<SliderState>,
    speed_slider: Entity<SliderState>,
    ffmpeg_input: Entity<InputState>,
    surface_dropdown: Entity<SelectState<NamedDropdown<SurfaceKind>>>,
    surface_color_picker: Entity<ColorPickerState>,
    surface_opacity_slider: Entity<SliderState>,
    surface_blur_slider: Entity<SliderState>,
    _select_task: Task<()>,
}

impl AppearanceControls {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let bg_cfg = InterfaceConfig::get(cx).background.clone();
        let surfaces_cfg = InterfaceConfig::get(cx).surfaces.clone();
        let selected_surface = SurfaceKind::Cards;

        let fit_items: Vec<_> = BackgroundFitMode::iter()
            .map(|mode| NamedDropdownItem {
                name: mode.name(),
                item: mode,
            })
            .collect();
        let fit_row = fit_items
            .iter()
            .position(|v| v.item == bg_cfg.fit_mode)
            .unwrap_or(0);
        let fit_dropdown = cx.new(|cx| {
            SelectState::new(
                NamedDropdown::new(fit_items),
                Some(IndexPath::new(fit_row)),
                window,
                cx,
            )
        });

        let pos_x_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(bg_cfg.position_x * 100.0)
        });
        let pos_y_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(bg_cfg.position_y * 100.0)
        });
        let bg_opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(5.0)
                .max(100.0)
                .step(1.0)
                .default_value(bg_cfg.opacity * 100.0)
        });
        let bg_blur_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(40.0)
                .step(1.0)
                .default_value(bg_cfg.blur)
        });
        let dim_color_picker = cx.new(|cx| {
            ColorPickerState::new(window, cx)
                .default_value(rgb_u32_to_hsla(bg_cfg.dim_color))
        });
        let dim_strength_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(90.0)
                .step(1.0)
                .default_value(bg_cfg.dim_strength * 100.0)
        });
        let speed_slider = cx.new(|_| {
            SliderState::new()
                .min(0.25)
                .max(2.0)
                .step(0.05)
                .default_value(bg_cfg.video_speed)
        });
        let ffmpeg_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("ffmpeg");
            if let Some(path) = &bg_cfg.ffmpeg_path {
                state.set_value(path.clone(), window, cx);
            }
            state
        });

        let surface_items: Vec<_> = SurfaceKind::iter()
            .map(|kind| NamedDropdownItem {
                name: kind.name(),
                item: kind,
            })
            .collect();
        let surface_dropdown = cx.new(|cx| {
            SelectState::new(
                NamedDropdown::new(surface_items),
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });

        let initial_surface_cfg = surfaces_cfg.get(selected_surface).clone();
        let initial_surface_color = initial_surface_cfg
            .color
            .map(rgb_u32_to_hsla)
            .unwrap_or_else(|| SurfaceTheme::get(cx).surface(selected_surface).bg.alpha(1.0));
        let surface_color_picker = cx.new(|cx| {
            ColorPickerState::new(window, cx).default_value(initial_surface_color)
        });
        let surface_opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(initial_surface_cfg.opacity * 100.0)
        });
        let surface_blur_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(30.0)
                .step(1.0)
                .default_value(initial_surface_cfg.blur)
        });

        cx.subscribe(&fit_dropdown, |_, _, event: &SelectEvent<NamedDropdown<BackgroundFitMode>>, cx| {
            let SelectEvent::Confirm(Some(mode)) = event else {
                return;
            };
            InterfaceConfig::get_mut(cx).background.fit_mode = *mode;
            InterfaceConfig::apply_theme(cx, false);
        })
        .detach();

        cx.subscribe(&pos_x_slider, |_, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(SliderValue::Single(v))
            | SliderEvent::Release(SliderValue::Single(v))) = event
            else {
                return;
            };
            InterfaceConfig::get_mut(cx).background.position_x = (*v / 100.0).clamp(0.0, 1.0);
            cx.refresh_windows();
        })
        .detach();

        cx.subscribe(&pos_y_slider, |_, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(SliderValue::Single(v))
            | SliderEvent::Release(SliderValue::Single(v))) = event
            else {
                return;
            };
            InterfaceConfig::get_mut(cx).background.position_y = (*v / 100.0).clamp(0.0, 1.0);
            cx.refresh_windows();
        })
        .detach();

        cx.subscribe(&bg_opacity_slider, |_, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(SliderValue::Single(v))
            | SliderEvent::Release(SliderValue::Single(v))) = event
            else {
                return;
            };
            InterfaceConfig::get_mut(cx).background.opacity = (*v / 100.0).clamp(0.05, 1.0);
            cx.refresh_windows();
        })
        .detach();

        cx.subscribe(&bg_blur_slider, |_, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(SliderValue::Single(v))
            | SliderEvent::Release(SliderValue::Single(v))) = event
            else {
                return;
            };
            InterfaceConfig::get_mut(cx).background.blur = v.clamp(0.0, 40.0);
            background::on_theme_or_config_updated(cx);
            cx.refresh_windows();
        })
        .detach();

        cx.subscribe(&dim_color_picker, |_, _, event: &ColorPickerEvent, cx| {
            let ColorPickerEvent::Change(Some(color)) = event else {
                return;
            };
            InterfaceConfig::get_mut(cx).background.dim_color = hsla_to_rgb_u32(*color);
            cx.refresh_windows();
        })
        .detach();

        cx.subscribe(&dim_strength_slider, |_, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(SliderValue::Single(v))
            | SliderEvent::Release(SliderValue::Single(v))) = event
            else {
                return;
            };
            InterfaceConfig::get_mut(cx).background.dim_strength = (*v / 100.0).clamp(0.0, 0.90);
            cx.refresh_windows();
        })
        .detach();

        cx.subscribe(&speed_slider, |_, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(SliderValue::Single(v))
            | SliderEvent::Release(SliderValue::Single(v))) = event
            else {
                return;
            };
            InterfaceConfig::get_mut(cx).background.video_speed = v.clamp(0.25, 2.0);
            cx.refresh_windows();
        })
        .detach();

        cx.subscribe_in(&ffmpeg_input, window, |_, entity, event: &InputEvent, _, cx| {
            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            let val = entity.read(cx).value().trim().to_string();
            InterfaceConfig::get_mut(cx).background.ffmpeg_path =
                if val.is_empty() { None } else { Some(val) };
        })
        .detach();

        cx.subscribe_in(
            &surface_dropdown,
            window,
            |this, _, event: &SelectEvent<NamedDropdown<SurfaceKind>>, window, cx| {
                let SelectEvent::Confirm(Some(kind)) = event else {
                    return;
                };
                this.selected_surface = *kind;
                this.sync_selected_surface_controls(window, cx);
                cx.notify();
            },
        )
        .detach();

        cx.subscribe(&surface_color_picker, |this, _, event: &ColorPickerEvent, cx| {
            let ColorPickerEvent::Change(Some(color)) = event else {
                return;
            };
            let kind = this.selected_surface;
            InterfaceConfig::get_mut(cx).surfaces.get_mut(kind).color =
                Some(hsla_to_rgb_u32(*color));
            InterfaceConfig::apply_theme(cx, false);
        })
        .detach();

        cx.subscribe_in(
            &surface_opacity_slider,
            window,
            |this, slider, event: &SliderEvent, window, cx| {
                let (SliderEvent::Change(SliderValue::Single(v))
                | SliderEvent::Release(SliderValue::Single(v))) = event
                else {
                    return;
                };
                let kind = this.selected_surface;
                let min_pct = kind.min_opacity() * 100.0;
                let clamped = v.clamp(min_pct, 100.0);
                InterfaceConfig::get_mut(cx).surfaces.get_mut(kind).opacity = clamped / 100.0;
                if matches!(event, SliderEvent::Release(_)) && (clamped - *v).abs() > 0.1 {
                    slider.update(cx, |s, cx| s.set_value(clamped, window, cx));
                }
                InterfaceConfig::apply_theme(cx, false);
            },
        )
        .detach();

        cx.subscribe(&surface_blur_slider, |this, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(SliderValue::Single(v))
            | SliderEvent::Release(SliderValue::Single(v))) = event
            else {
                return;
            };
            let kind = this.selected_surface;
            InterfaceConfig::get_mut(cx).surfaces.get_mut(kind).blur = v.clamp(0.0, 30.0);
            InterfaceConfig::apply_theme(cx, false);
        })
        .detach();

        Self {
            selected_surface,
            fit_dropdown,
            pos_x_slider,
            pos_y_slider,
            bg_opacity_slider,
            bg_blur_slider,
            dim_color_picker,
            dim_strength_slider,
            speed_slider,
            ffmpeg_input,
            surface_dropdown,
            surface_color_picker,
            surface_opacity_slider,
            surface_blur_slider,
            _select_task: Task::ready(()),
        }
    }

    fn sync_selected_surface_controls(&mut self, window: &mut Window, cx: &mut App) {
        let kind = self.selected_surface;
        let cfg = InterfaceConfig::get(cx).surfaces.get(kind).clone();
        let resolved = SurfaceTheme::get(cx).surface(kind).clone();
        let color = cfg
            .color
            .map(rgb_u32_to_hsla)
            .unwrap_or_else(|| resolved.bg.alpha(1.0));

        self.surface_color_picker
            .update(cx, |p, cx| p.set_value(color, window, cx));
        self.surface_opacity_slider
            .update(cx, |s, cx| s.set_value(cfg.opacity * 100.0, window, cx));
        self.surface_blur_slider
            .update(cx, |s, cx| s.set_value(cfg.blur, window, cx));
    }

    fn sync_all_from_config(&mut self, window: &mut Window, cx: &mut App) {
        let bg = InterfaceConfig::get(cx).background.clone();
        let fit_row = BackgroundFitMode::iter()
            .position(|m| m == bg.fit_mode)
            .unwrap_or(0);
        self.fit_dropdown
            .update(cx, |d, cx| d.set_selected_index(Some(IndexPath::new(fit_row)), window, cx));
        self.pos_x_slider
            .update(cx, |s, cx| s.set_value(bg.position_x * 100.0, window, cx));
        self.pos_y_slider
            .update(cx, |s, cx| s.set_value(bg.position_y * 100.0, window, cx));
        self.bg_opacity_slider
            .update(cx, |s, cx| s.set_value(bg.opacity * 100.0, window, cx));
        self.bg_blur_slider
            .update(cx, |s, cx| s.set_value(bg.blur, window, cx));
        self.dim_color_picker
            .update(cx, |p, cx| p.set_value(rgb_u32_to_hsla(bg.dim_color), window, cx));
        self.dim_strength_slider
            .update(cx, |s, cx| s.set_value(bg.dim_strength * 100.0, window, cx));
        self.speed_slider
            .update(cx, |s, cx| s.set_value(bg.video_speed, window, cx));
        self.ffmpeg_input.update(cx, |input, cx| {
            input.set_value(bg.ffmpeg_path.clone().unwrap_or_default(), window, cx);
        });
        self.sync_selected_surface_controls(window, cx);
    }

    fn pick_background_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Background (PNG, JPG, WebP, GIF, MP4, WebM)".into()),
        });

        let entity = cx.entity();
        self._select_task = window.spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            _ = cx.update_window_entity(&entity, move |_, window, cx| {
                background::import_background_file(path, window, cx);
            });
        });
    }

    fn pick_ffmpeg_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select FFmpeg Executable".into()),
        });

        let entity = cx.entity();
        self._select_task = window.spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            _ = cx.update_window_entity(&entity, move |this, window, cx| {
                let text = path.to_string_lossy().to_string();
                this.ffmpeg_input
                    .update(cx, |input, cx| input.set_value(text.clone(), window, cx));
                InterfaceConfig::get_mut(cx).background.ffmpeg_path = Some(text);
                cx.notify();
            });
        });
    }
}

pub(super) fn create_page(data: &DataEntities, window: &mut Window, cx: &mut App) -> SettingPage {
    let controls = cx.new(|cx| AppearanceControls::new(window, cx));

    SettingPage {
        title: t::settings::appearance,
        groups: vec![
            SettingGroup {
                title: Some(t::settings::appearance::theme),
                items: vec![
                    SettingItem {
                        title: t::settings::appearance::theme::base_theme,
                        description: t::settings::appearance::theme::base_theme_desc,
                        widget: create_theme_dropdown(window, cx),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::theme::open_theme_folder,
                        description: t::settings::appearance::theme::open_theme_folder_desc,
                        widget: SettingItemWidget::Any(Rc::new({
                            let theme_folder = data.theme_folder.clone();
                            move |_, _| {
                                Button::new("open-theme-folder")
                                    .info()
                                    .icon(PandoraIcon::FolderOpen)
                                    .label(t::settings::appearance::theme::open_theme_folder())
                                    .on_click({
                                        let theme_folder = theme_folder.clone();
                                        move |_, window, cx| {
                                            crate::open_folder(&theme_folder, window, cx);
                                        }
                                    })
                                    .into_any_element()
                            }
                        })),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::theme::font,
                        description: t::settings::appearance::theme::font_desc,
                        widget: create_font_dropdown(window, cx),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::theme::font_size,
                        description: t::settings::appearance::theme::font_size_desc,
                        widget: SettingItemWidget::Integer {
                            get: |cx| cx.theme().font_size.as_f32().round() as i32,
                            set: |val, cx| {
                                InterfaceConfig::get_mut(cx).set_font_size(val);
                                InterfaceConfig::apply_theme(cx, true);
                            },
                            min: Some(8),
                            max: Some(32),
                        },
                        ..Default::default()
                    },
                ]
                .into(),
                searched_items: None,
            },
            SettingGroup {
                title: Some(t::settings::appearance::background),
                items: create_background_items(&controls, cx),
                searched_items: None,
            },
            SettingGroup {
                title: Some(t::settings::appearance::surfaces),
                items: create_surface_items(&controls, cx),
                searched_items: None,
            },
            SettingGroup {
                title: Some(t::settings::appearance::window),
                items: vec![
                    SettingItem {
                        title: t::settings::appearance::window::use_os_titlebar,
                        description: t::settings::appearance::window::use_os_titlebar_desc,
                        widget: SettingItemWidget::Switch(
                            |cfg| cfg.use_os_titlebar,
                            |cfg, val| cfg.use_os_titlebar = val,
                        ),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::window::hide_main_window,
                        description: t::settings::appearance::window::hide_main_window_desc,
                        widget: SettingItemWidget::Switch(
                            |cfg| cfg.hide_main_window_on_launch,
                            |cfg, val| cfg.hide_main_window_on_launch = val,
                        ),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::window::quit_when_main_window_closed,
                        description:
                            t::settings::appearance::window::quit_when_main_window_closed_desc,
                        widget: SettingItemWidget::Switch(
                            |cfg| cfg.quit_on_main_closed,
                            |cfg, val| cfg.quit_on_main_closed = val,
                        ),
                        ..Default::default()
                    },
                ]
                .into(),
                searched_items: None,
            },
            SettingGroup {
                title: Some(t::settings::appearance::sidebar),
                items: vec![
                    SettingItem {
                        title: t::settings::appearance::sidebar::show_sidebar_icons,
                        description: t::settings::appearance::sidebar::show_sidebar_icons_desc,
                        widget: SettingItemWidget::Switch(
                            |cfg| cfg.show_sidebar_icons,
                            |cfg, val| cfg.show_sidebar_icons = val,
                        ),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::sidebar::show_quickplay_page,
                        description: t::settings::appearance::sidebar::show_quickplay_page_desc,
                        widget: SettingItemWidget::Switch(
                            |cfg| cfg.show_quickplay_page,
                            |cfg, val| cfg.show_quickplay_page = val,
                        ),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::sidebar::show_recent_instances,
                        description: t::settings::appearance::sidebar::show_recent_instances_desc,
                        widget: SettingItemWidget::Switch(
                            |cfg| cfg.show_sidebar_recent_instances,
                            |cfg, val| cfg.show_sidebar_recent_instances = val,
                        ),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::sidebar::show_instances_list,
                        description: t::settings::appearance::sidebar::show_instances_list_desc,
                        widget: SettingItemWidget::Switch(
                            |cfg| cfg.show_sidebar_instances,
                            |cfg, val| cfg.show_sidebar_instances = val,
                        ),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::sidebar::instances_mode,
                        description: t::settings::appearance::sidebar::instances_mode_desc,
                        widget: create_sidebar_instances_mode_dropdown(window, cx),
                        ..Default::default()
                    },
                ]
                .into(),
                searched_items: None,
            },
        ]
        .into(),
        searched_groups: None,
    }
}

fn slider_with_label(
    slider_state: &Entity<SliderState>,
    label: impl Into<SharedString>,
    cx: &App,
) -> AnyElement {
    h_flex()
        .w(px(210.0))
        .max_w_full()
        .gap_2()
        .items_center()
        .child(Slider::new(slider_state).flex_1())
        .child(
            div()
                .w(px(46.0))
                .text_xs()
                .text_right()
                .text_color(cx.theme().muted_foreground)
                .child(label.into()),
        )
        .into_any_element()
}

fn create_background_items(controls: &Entity<AppearanceControls>, cx: &App) -> Rc<[SettingItem]> {
    let state = controls.read(cx);
    let fit_dropdown = state.fit_dropdown.clone();
    let pos_x_slider = state.pos_x_slider.clone();
    let pos_y_slider = state.pos_y_slider.clone();
    let bg_opacity_slider = state.bg_opacity_slider.clone();
    let bg_blur_slider = state.bg_blur_slider.clone();
    let dim_color_picker = state.dim_color_picker.clone();
    let dim_strength_slider = state.dim_strength_slider.clone();
    let speed_slider = state.speed_slider.clone();
    let ffmpeg_input = state.ffmpeg_input.clone();

    vec![
        SettingItem {
            title: t::settings::appearance::background::media,
            description: t::settings::appearance::background::media_desc,
            widget: SettingItemWidget::Any(Rc::new({
                let controls = controls.clone();
                move |_, cx| {
                    let status = background::status(cx);
                    let preview_box = div()
                        .relative()
                        .w(px(160.0))
                        .h(px(90.0))
                        .rounded(cx.theme().radius)
                        .overflow_hidden()
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(SurfaceTheme::get(cx).base_background)
                        .when_else(
                            status.active,
                            |this| this.child(background::render_background_layer(cx)),
                            |this| {
                                this.child(
                                    h_flex()
                                        .size_full()
                                        .justify_center()
                                        .items_center()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Default"),
                                )
                            },
                        );

                    let status_text: Option<(SharedString, bool)> = if let Some(err) = status.last_error {
                        Some((SharedString::from(err), true))
                    } else if status.animated_blur_disabled
                        && matches!(status.kind, Some(MediaKind::AnimatedImage | MediaKind::Video))
                    {
                        Some(("Animated blur disabled for performance".into(), false))
                    } else if let Some(backend) = status.backend_label {
                        let label = if status.paused {
                            format!("{backend} (Paused)")
                        } else {
                            backend.to_string()
                        };
                        Some((label.into(), false))
                    } else {
                        None
                    };

                    v_flex()
                        .items_end()
                        .gap_2()
                        .child(preview_box)
                        .when_some(status_text, |this, (txt, is_error)| {
                            let color = if is_error {
                                cx.theme().danger
                            } else {
                                cx.theme().muted_foreground
                            };
                            this.child(
                                div()
                                    .max_w(px(260.0))
                                    .text_xs()
                                    .text_right()
                                    .text_color(color)
                                    .child(txt),
                            )
                        })
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .justify_end()
                                .child(
                                    Button::new("choose-bg")
                                        .small()
                                        .info()
                                        .icon(PandoraIcon::FolderOpen)
                                        .label(t::settings::appearance::background::choose())
                                        .on_click({
                                            let controls = controls.clone();
                                            move |_, window, cx| {
                                                controls.update(cx, |c, cx| {
                                                    c.pick_background_file(window, cx);
                                                });
                                            }
                                        }),
                                )
                                .child(
                                    Button::new("remove-bg")
                                        .small()
                                        .danger()
                                        .disabled(!status.active)
                                        .label(t::settings::appearance::background::remove())
                                        .on_click(move |_, _, cx| {
                                            background::remove_background(cx);
                                        }),
                                )
                                .child(
                                    Button::new("reset-appearance")
                                        .small()
                                        .label(t::settings::appearance::background::reset())
                                        .on_click({
                                            let controls = controls.clone();
                                            move |_, window, cx| {
                                                background::reset_all_appearance(cx);
                                                controls.update(cx, |c, cx| {
                                                    c.sync_all_from_config(window, cx);
                                                });
                                            }
                                        }),
                                ),
                        )
                        .into_any_element()
                }
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::fit_mode,
            description: t::settings::appearance::background::fit_mode_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, _| {
                Select::new(&fit_dropdown).w(px(200.0)).into_any_element()
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::position_x,
            description: t::settings::appearance::background::position_x_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, cx| {
                let pct = (InterfaceConfig::get(cx).background.position_x * 100.0).round() as i32;
                slider_with_label(&pos_x_slider, format!("{pct}%"), cx)
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::position_y,
            description: t::settings::appearance::background::position_y_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, cx| {
                let pct = (InterfaceConfig::get(cx).background.position_y * 100.0).round() as i32;
                slider_with_label(&pos_y_slider, format!("{pct}%"), cx)
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::opacity,
            description: t::settings::appearance::background::opacity_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, cx| {
                let pct = (InterfaceConfig::get(cx).background.opacity * 100.0).round() as i32;
                slider_with_label(&bg_opacity_slider, format!("{pct}%"), cx)
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::blur,
            description: t::settings::appearance::background::blur_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, cx| {
                let blur = InterfaceConfig::get(cx).background.blur.round() as i32;
                slider_with_label(&bg_blur_slider, format!("{blur}px"), cx)
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::dim_color,
            description: t::settings::appearance::background::dim_color_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, _| {
                ColorPicker::new(&dim_color_picker)
                    .anchor(Anchor::TopRight)
                    .into_any_element()
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::dim_strength,
            description: t::settings::appearance::background::dim_strength_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, cx| {
                let pct = (InterfaceConfig::get(cx).background.dim_strength * 100.0).round() as i32;
                slider_with_label(&dim_strength_slider, format!("{pct}%"), cx)
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::video_speed,
            description: t::settings::appearance::background::video_speed_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, cx| {
                let spd = InterfaceConfig::get(cx).background.video_speed;
                slider_with_label(&speed_slider, format!("{spd:.2}x"), cx)
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::background::ffmpeg_path,
            description: t::settings::appearance::background::ffmpeg_path_desc,
            widget: SettingItemWidget::Any(Rc::new({
                let controls = controls.clone();
                move |_, _| {
                    h_flex()
                        .w(px(240.0))
                        .max_w_full()
                        .gap_1p5()
                        .items_center()
                        .child(Input::new(&ffmpeg_input).small().flex_1())
                        .child(
                            Button::new("browse-ffmpeg")
                                .small()
                                .icon(PandoraIcon::FolderOpen)
                                .on_click({
                                    let controls = controls.clone();
                                    move |_, window, cx| {
                                        controls.update(cx, |c, cx| {
                                            c.pick_ffmpeg_file(window, cx);
                                        });
                                    }
                                }),
                        )
                        .child(
                            Button::new("clear-ffmpeg")
                                .small()
                                .label("Clear")
                                .on_click({
                                    let controls = controls.clone();
                                    move |_, window, cx| {
                                        InterfaceConfig::get_mut(cx).background.ffmpeg_path = None;
                                        controls.update(cx, |c, cx| {
                                            c.ffmpeg_input.update(cx, |input, cx| {
                                                input.set_value("", window, cx);
                                            });
                                        });
                                    }
                                }),
                        )
                        .into_any_element()
                }
            })),
            ..Default::default()
        },
    ]
    .into()
}

fn create_surface_items(controls: &Entity<AppearanceControls>, cx: &App) -> Rc<[SettingItem]> {
    let state = controls.read(cx);
    let surface_dropdown = state.surface_dropdown.clone();
    let surface_color_picker = state.surface_color_picker.clone();
    let surface_opacity_slider = state.surface_opacity_slider.clone();
    let surface_blur_slider = state.surface_blur_slider.clone();

    vec![
        SettingItem {
            title: t::settings::appearance::surfaces::target,
            description: t::settings::appearance::surfaces::target_desc,
            widget: SettingItemWidget::Any(Rc::new(move |_, _| {
                Select::new(&surface_dropdown).w(px(200.0)).into_any_element()
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::surfaces::color,
            description: t::settings::appearance::surfaces::color_desc,
            widget: SettingItemWidget::Any(Rc::new({
                let controls = controls.clone();
                move |_, cx| {
                    let kind = controls.read(cx).selected_surface;
                    let has_override = InterfaceConfig::get(cx).surfaces.get(kind).color.is_some();
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            ColorPicker::new(&surface_color_picker)
                                .anchor(Anchor::TopRight),
                        )
                        .child(
                            Button::new("surface-color-default")
                                .small()
                                .disabled(!has_override)
                                .label("Default")
                                .on_click({
                                    let controls = controls.clone();
                                    move |_, window, cx| {
                                        let kind = controls.read(cx).selected_surface;
                                        InterfaceConfig::get_mut(cx).surfaces.get_mut(kind).color =
                                            None;
                                        InterfaceConfig::apply_theme(cx, false);
                                        controls.update(cx, |c, cx| {
                                            c.sync_selected_surface_controls(window, cx);
                                        });
                                    }
                                }),
                        )
                        .into_any_element()
                }
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::surfaces::opacity,
            description: t::settings::appearance::surfaces::opacity_desc,
            widget: SettingItemWidget::Any(Rc::new({
                let controls = controls.clone();
                move |_, cx| {
                    let kind = controls.read(cx).selected_surface;
                    let pct = (InterfaceConfig::get(cx)
                        .surfaces
                        .get(kind)
                        .opacity
                        .clamp(kind.min_opacity(), 1.0)
                        * 100.0)
                        .round() as i32;
                    slider_with_label(&surface_opacity_slider, format!("{pct}%"), cx)
                }
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::surfaces::blur,
            description: t::settings::appearance::surfaces::blur_desc,
            widget: SettingItemWidget::Any(Rc::new({
                let controls = controls.clone();
                move |_, cx| {
                    let kind = controls.read(cx).selected_surface;
                    let blur = InterfaceConfig::get(cx).surfaces.get(kind).blur.round() as i32;
                    slider_with_label(&surface_blur_slider, format!("{blur}px"), cx)
                }
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::surfaces::show_border,
            description: t::settings::appearance::surfaces::show_border_desc,
            widget: SettingItemWidget::Any(Rc::new({
                let controls = controls.clone();
                move |_, cx| {
                    let kind = controls.read(cx).selected_surface;
                    let checked = InterfaceConfig::get(cx).surfaces.get(kind).show_border;
                    Switch::new("surface-show-border")
                        .checked(checked)
                        .on_click({
                            let controls = controls.clone();
                            move |value, _, cx| {
                                let kind = controls.read(cx).selected_surface;
                                InterfaceConfig::get_mut(cx)
                                    .surfaces
                                    .get_mut(kind)
                                    .show_border = *value;
                                InterfaceConfig::apply_theme(cx, false);
                            }
                        })
                        .into_any_element()
                }
            })),
            ..Default::default()
        },
        SettingItem {
            title: t::settings::appearance::surfaces::reset_surface,
            description: t::settings::appearance::surfaces::reset_surface_desc,
            widget: SettingItemWidget::Any(Rc::new({
                let controls = controls.clone();
                move |_, _| {
                    Button::new("reset-selected-surface")
                        .small()
                        .label(t::settings::appearance::surfaces::reset_surface())
                        .on_click({
                            let controls = controls.clone();
                            move |_, window, cx| {
                                let kind = controls.read(cx).selected_surface;
                                *InterfaceConfig::get_mut(cx).surfaces.get_mut(kind) =
                                    kind.default_style();
                                InterfaceConfig::apply_theme(cx, false);
                                controls.update(cx, |c, cx| {
                                    c.sync_selected_surface_controls(window, cx);
                                });
                            }
                        })
                        .into_any_element()
                }
            })),
            ..Default::default()
        },
    ]
    .into()
}

fn create_theme_dropdown(window: &mut Window, cx: &mut App) -> SettingItemWidget {
    let themes = ThemeRegistry::global(cx)
        .sorted_themes()
        .iter()
        .map(|theme| NamedDropdownItem {
            name: DropdownName::Literal(theme.name.clone()),
            item: theme.name.clone(),
        })
        .collect();

    let initial = cx.theme().theme_name().clone();
    let dropdown = SearchableNamedDropdown::create_and_select(themes, initial, window, cx);

    cx.subscribe(&dropdown, |_, event: &SelectEvent<_>, cx| {
        let SelectEvent::Confirm(Some(theme_name)) = event else {
            return;
        };
        InterfaceConfig::get_mut(cx).set_active_theme(theme_name.clone());
        InterfaceConfig::apply_theme(cx, true);
    })
    .detach();

    SettingItemWidget::Any(Rc::new(move |_, _| {
        Select::new(&dropdown).menu_width(px(200.0)).into_any_element()
    }))
}

fn create_font_dropdown(window: &mut Window, cx: &mut App) -> SettingItemWidget {
    let fonts = cx
        .text_system()
        .all_font_names()
        .iter()
        .filter(|name| !name.starts_with('.'))
        .map(|font_name| {
            let font_name = SharedString::from(font_name);
            NamedDropdownItem {
                name: font_name.clone().into(),
                item: font_name,
            }
        })
        .collect();

    let initial = cx.theme().font_family.clone();
    let dropdown = SearchableNamedDropdown::create_and_select(fonts, initial, window, cx);

    cx.subscribe(&dropdown, |_, event: &SelectEvent<_>, cx| {
        let SelectEvent::Confirm(Some(font_family)) = event else {
            return;
        };

        InterfaceConfig::get_mut(cx).set_font_family(font_family.clone());
        InterfaceConfig::apply_theme(cx, true);
    })
    .detach();

    SettingItemWidget::Any(Rc::new(move |_, _| {
        Select::new(&dropdown).menu_width(px(200.0)).into_any_element()
    }))
}

fn create_sidebar_instances_mode_dropdown(window: &mut Window, cx: &mut App) -> SettingItemWidget {
    let items: Vec<_> = SidebarInstancesMode::iter()
        .map(|mode| NamedDropdownItem {
            name: mode.name(),
            item: mode,
        })
        .collect();
    let current = InterfaceConfig::get(cx).sidebar_instances_mode;
    let row = items.iter().position(|v| v.item == current).unwrap_or(0);
    let dropdown = cx.new(|cx| {
        SelectState::new(
            NamedDropdown::new(items),
            Some(IndexPath::new(row)),
            window,
            cx,
        )
    });

    cx.subscribe(
        &dropdown,
        |_, event: &SelectEvent<NamedDropdown<SidebarInstancesMode>>, cx| {
            let SelectEvent::Confirm(Some(mode)) = event else {
                return;
            };
            InterfaceConfig::get_mut(cx).sidebar_instances_mode = *mode;
            cx.refresh_windows();
        },
    )
    .detach();

    SettingItemWidget::Any(Rc::new(move |_, _| {
        Select::new(&dropdown).w(px(200.0)).into_any_element()
    }))
}
