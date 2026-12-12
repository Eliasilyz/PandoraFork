use std::{
    fs::File,
    io::{BufReader, BufWriter},
    path::{Path, PathBuf},
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{
    AnyElement, App, BorrowAppContext, Bounds, Corners, DevicePixels, Element, ElementId, Global,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, RenderImage,
    Size, Style, Styled, Task, Window, div, prelude::FluentBuilder,
};
use gpui_component::{
    WindowExt,
    notification::{Notification, NotificationType},
};
use image::{Frame, ImageBuffer, ImageFormat, Rgba, imageops::FilterType};
use parking_lot::Mutex;

use crate::{
    interface_config::{BackgroundFitMode, InterfaceConfig},
    theme_surfaces::{SurfaceTheme, compute_background_bounds, rgb_u32_to_hsla},
};

pub mod blur;
pub mod gif_stream;
pub mod video;
#[cfg(windows)]
pub mod video_mf;

const BACKGROUNDS_DIR_NAME: &str = "backgrounds";
const MAX_STATIC_BYTES: u64 = 50 * 1024 * 1024;
const MAX_GIF_BYTES: u64 = 100 * 1024 * 1024;
const MAX_VIDEO_BYTES: u64 = 500 * 1024 * 1024;
const MAX_STATIC_DIM: u32 = 1920;
const STATIC_BLUR_PREVIEW_DIM: u32 = 480;
const ANIMATED_BLUR_DIM: u32 = 240;
const ANIMATED_BLUR_BUDGET: Duration = Duration::from_millis(12);
const PAINT_HEARTBEAT_TIMEOUT: Duration = Duration::from_millis(650);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    StaticImage,
    AnimatedImage,
    Video,
}

#[derive(Clone)]
pub struct BackgroundFrameInfo {
    pub image: Arc<RenderImage>,
    pub logical_size: Size<DevicePixels>,
}

#[derive(Clone, Debug)]
pub struct BackgroundStatus {
    pub active: bool,
    pub kind: Option<MediaKind>,
    pub backend_label: Option<&'static str>,
    pub paused: bool,
    pub animated_blur_disabled: bool,
    pub last_error: Option<String>,
}

struct QueuedFrame {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    blurred_bgra: Option<(u32, u32, Vec<u8>)>,
    duration: Duration,
    blur_too_slow: bool,
    backend_name: &'static str,
}

struct DecoderParams {
    blur_radius: Arc<Mutex<(f32, f32)>>, // (bg_blur, surface_blur)
    animated_blur_disabled: Arc<AtomicBool>,
}

struct ActiveDecoder {
    stop: Arc<AtomicBool>,
    ffmpeg_child: Arc<Mutex<Option<Child>>>,
    join_handle: Option<std::thread::JoinHandle<()>>,
    pump_task: Option<Task<()>>,
}

impl ActiveDecoder {
    fn shutdown_resources(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Drop pump task first so the bounded receiver closes and unblocks any pending send.
        self.pump_task.take();
        let mut child = self.ffmpeg_child.lock().take();
        // Kill any active ffmpeg child process so read_exact unblocks immediately.
        if let Some(child) = child.as_mut() {
            let _ = child.kill();
        }
        reap_decoder_resources(child, self.join_handle.take());
    }

    fn stop(mut self) {
        self.shutdown_resources();
    }
}

impl Drop for ActiveDecoder {
    fn drop(&mut self) {
        self.shutdown_resources();
    }
}

fn reap_decoder_resources(child: Option<Child>, join_handle: Option<std::thread::JoinHandle<()>>) {
    if child.is_none() && join_handle.is_none() {
        return;
    }

    if let Err(err) = std::thread::Builder::new().name("pandora-bg-reaper".to_string()).spawn(move || {
        if let Some(mut child) = child {
            let _ = child.wait();
        }
        if let Some(handle) = join_handle {
            let _ = handle.join();
        }
    }) {
        log::warn!("Failed to start background decoder reaper: {err}");
    }
}

pub struct BackgroundManager {
    launcher_dir: Arc<Path>,
    main_window_hidden: Arc<AtomicBool>,
    active_file: Option<PathBuf>,
    media_kind: Option<MediaKind>,
    backend_label: Option<&'static str>,

    main_frame: Option<BackgroundFrameInfo>,
    blurred_bg_frame: Option<BackgroundFrameInfo>,
    blurred_surface_frame: Option<BackgroundFrameInfo>,

    /// Compact 480px-max BGRA thumbnail of static image so live blur adjustments
    /// never duplicate the full-resolution image in memory.
    static_blur_source: Option<(u32, u32, Vec<u8>)>,
    static_logical_size: Option<Size<DevicePixels>>,

    decoder: Option<ActiveDecoder>,
    blur_params: DecoderParams,
    last_blur_values: (f32, f32),
    animated_blur_disabled: bool,

    game_running: bool,
    window_minimized: bool,
    app_quitting: bool,
    last_paint_ms: Arc<AtomicU64>,
    startup_epoch: Instant,

    load_generation: u64,
    _load_task: Task<()>,
    _import_task: Task<()>,
    last_error: Option<String>,
}

impl Global for BackgroundManager {}

pub fn init(launcher_dir: PathBuf, main_window_hidden: Arc<AtomicBool>, cx: &mut App) {
    let manager = BackgroundManager {
        launcher_dir: launcher_dir.into(),
        main_window_hidden,
        active_file: None,
        media_kind: None,
        backend_label: None,
        main_frame: None,
        blurred_bg_frame: None,
        blurred_surface_frame: None,
        static_blur_source: None,
        static_logical_size: None,
        decoder: None,
        blur_params: DecoderParams {
            blur_radius: Arc::new(Mutex::new((0.0, 0.0))),
            animated_blur_disabled: Arc::new(AtomicBool::new(false)),
        },
        last_blur_values: (0.0, 0.0),
        animated_blur_disabled: false,
        game_running: false,
        window_minimized: false,
        app_quitting: false,
        last_paint_ms: Arc::new(AtomicU64::new(0)),
        startup_epoch: Instant::now(),
        load_generation: 0,
        _load_task: Task::ready(()),
        _import_task: Task::ready(()),
        last_error: None,
    };
    cx.set_global(manager);

    if InterfaceConfig::get(cx).background.file_name.is_some() {
        sync_from_config(cx);
    }
}

pub fn is_active(cx: &App) -> bool {
    cx.try_global::<BackgroundManager>()
        .is_some_and(|m| m.active_file.is_some() && m.main_frame.is_some())
}

pub fn status(cx: &App) -> BackgroundStatus {
    let Some(m) = cx.try_global::<BackgroundManager>() else {
        return BackgroundStatus {
            active: false,
            kind: None,
            backend_label: None,
            paused: false,
            animated_blur_disabled: false,
            last_error: None,
        };
    };
    BackgroundStatus {
        active: m.active_file.is_some() && m.main_frame.is_some(),
        kind: m.media_kind,
        backend_label: m.backend_label,
        paused: m.should_pause(),
        animated_blur_disabled: m.animated_blur_disabled,
        last_error: m.last_error.clone(),
    }
}

pub fn current_main_frame(cx: &App) -> Option<BackgroundFrameInfo> {
    let m = cx.try_global::<BackgroundManager>()?;
    let bg_blur = InterfaceConfig::get(cx).background.blur;
    if bg_blur > 0.5 && let Some(blurred) = &m.blurred_bg_frame {
        return Some(blurred.clone());
    }
    m.main_frame.clone()
}

pub fn current_blurred_frame(cx: &App) -> Option<BackgroundFrameInfo> {
    let m = cx.try_global::<BackgroundManager>()?;
    if m.animated_blur_disabled && matches!(m.media_kind, Some(MediaKind::AnimatedImage | MediaKind::Video)) {
        return None;
    }
    m.blurred_surface_frame.clone().or_else(|| m.blurred_bg_frame.clone())
}

pub fn on_theme_or_config_updated(cx: &mut App) {
    if !cx.has_global::<BackgroundManager>() {
        return;
    }
    let (has_file, bg_blur, surface_blur) = {
        let cfg = InterfaceConfig::get(cx);
        let max_surface_blur = [
            cfg.surfaces.cards.blur,
            cfg.surfaces.sidebar.blur,
            cfg.surfaces.top_bar.blur,
            cfg.surfaces.modals.blur,
            cfg.surfaces.dropdowns.blur,
            cfg.surfaces.inputs.blur,
        ]
        .into_iter()
        .fold(0.0f32, f32::max);
        (cfg.background.file_name.is_some(), cfg.background.blur, max_surface_blur)
    };

    if !has_file {
        clear_active_media(cx);
        return;
    }

    let needs_reload = cx.global::<BackgroundManager>().active_file.is_none();
    if needs_reload {
        sync_from_config(cx);
        return;
    }

    let old_blurs = cx.update_global::<BackgroundManager, _>(|m, _| {
        *m.blur_params.blur_radius.lock() = (bg_blur, surface_blur);
        if (m.last_blur_values.0 - bg_blur).abs() > 0.25
            || (m.last_blur_values.1 - surface_blur).abs() > 0.25
        {
            m.last_blur_values = (bg_blur, surface_blur);
            if m.media_kind == Some(MediaKind::StaticImage) {
                return m.rebuild_static_blurs(bg_blur, surface_blur);
            }
        }
        (None, None)
    });
    if let Some(old) = old_blurs.0 {
        cx.drop_image(old.image, None);
    }
    if let Some(old) = old_blurs.1 {
        cx.drop_image(old.image, None);
    }
}

pub fn set_game_running(running: bool, cx: &mut App) {
    if !cx.has_global::<BackgroundManager>() {
        return;
    }
    let changed = cx.update_global::<BackgroundManager, _>(|m, _| {
        if m.game_running == running {
            false
        } else {
            m.game_running = running;
            true
        }
    });
    if changed {
        update_playback_state(cx);
    }
}

pub fn icons_should_pause(cx: &App) -> bool {
    cx.try_global::<BackgroundManager>()
        .is_none_or(|manager| manager.should_pause())
        || is_app_window_minimized_or_hidden()
}

pub fn set_window_hidden(hidden: bool, cx: &mut App) {
    if !cx.has_global::<BackgroundManager>() {
        return;
    }
    cx.global::<BackgroundManager>()
        .main_window_hidden
        .store(hidden, Ordering::SeqCst);
    update_playback_state(cx);
}

pub fn notify_window_rendered(cx: &mut App) {
    let Some(m) = cx.try_global::<BackgroundManager>() else {
        return;
    };
    if m.active_file.is_none() {
        return;
    }
    let now_ms = m.startup_epoch.elapsed().as_millis() as u64;
    m.last_paint_ms.store(now_ms, Ordering::Relaxed);

    let os_minimized = is_app_window_minimized_or_hidden();
    let should_update = {
        let m = cx.global::<BackgroundManager>();
        m.window_minimized != os_minimized
            || (matches!(m.media_kind, Some(MediaKind::AnimatedImage | MediaKind::Video))
                && !os_minimized
                && !m.game_running
                && !m.main_window_hidden.load(Ordering::SeqCst)
                && !m.app_quitting
                && m.decoder.is_none())
    };

    if should_update {
        cx.global_mut::<BackgroundManager>().window_minimized = os_minimized;
        update_playback_state(cx);
    }
}

pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<BackgroundManager>() {
        return;
    }
    cx.global_mut::<BackgroundManager>().app_quitting = true;
    stop_decoder(cx);
}

pub fn remove_background(cx: &mut App) {
    InterfaceConfig::get_mut(cx).background.file_name = None;
    clear_active_media(cx);
    if let Some(m) = cx.try_global::<BackgroundManager>() {
        let dir = m.launcher_dir.join(BACKGROUNDS_DIR_NAME);
        cleanup_backgrounds_dir(&dir, None);
    }
    InterfaceConfig::apply_theme(cx, false);
}

pub fn reset_all_appearance(cx: &mut App) {
    {
        let cfg = InterfaceConfig::get_mut(cx);
        cfg.background = Default::default();
        cfg.surfaces = Default::default();
        cfg.active_theme = None;
        cfg.font_family = None;
        cfg.font_size = None;
    }
    clear_active_media(cx);
    if let Some(m) = cx.try_global::<BackgroundManager>() {
        let dir = m.launcher_dir.join(BACKGROUNDS_DIR_NAME);
        cleanup_backgrounds_dir(&dir, None);
    }
    InterfaceConfig::apply_theme(cx, false);
}

pub fn import_background_file(source: PathBuf, window: &mut Window, cx: &mut App) {
    let Some((launcher_dir, ffmpeg_path)) = cx.try_global::<BackgroundManager>().map(|m| {
        (
            m.launcher_dir.clone(),
            InterfaceConfig::get(cx).background.ffmpeg_path.clone(),
        )
    }) else {
        return;
    };

    let window_handle = window.window_handle();
    let task = cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { validate_and_copy_background(&source, &launcher_dir, ffmpeg_path.as_deref()) })
            .await;

        _ = cx.update(|cx| match result {
            Ok((copied_name, copied_path)) => {
                if let Some(m) = cx.try_global::<BackgroundManager>() {
                    let dir = m.launcher_dir.join(BACKGROUNDS_DIR_NAME);
                    cleanup_backgrounds_dir(&dir, Some(&copied_path));
                }
                InterfaceConfig::get_mut(cx).background.file_name = Some(copied_name);
                if cx.has_global::<BackgroundManager>() {
                    let m = cx.global_mut::<BackgroundManager>();
                    m.last_error = None;
                    m.animated_blur_disabled = false;
                    m.blur_params.animated_blur_disabled.store(false, Ordering::SeqCst);
                }
                sync_from_config(cx);
                InterfaceConfig::apply_theme(cx, false);
            },
            Err(err_msg) => {
                if cx.has_global::<BackgroundManager>() {
                    cx.global_mut::<BackgroundManager>().last_error = Some(err_msg.clone());
                }
                _ = window_handle.update(cx, |_, window, cx| {
                    let note = Notification::new()
                        .autohide(false)
                        .with_type(NotificationType::Error)
                        .title(err_msg);
                    window.push_notification(note, cx);
                });
                cx.refresh_windows();
            },
        });
    });

    cx.global_mut::<BackgroundManager>()._import_task = task;
}

fn sync_from_config(cx: &mut App) {
    let Some(file_name) = InterfaceConfig::get(cx).background.file_name.clone() else {
        clear_active_media(cx);
        return;
    };
    let Some(launcher_dir) = cx.try_global::<BackgroundManager>().map(|m| m.launcher_dir.clone()) else {
        return;
    };
    let path = launcher_dir.join(BACKGROUNDS_DIR_NAME).join(&file_name);

    stop_decoder(cx);

    let generation = {
        let m = cx.global_mut::<BackgroundManager>();
        m.load_generation = m.load_generation.wrapping_add(1);
        m.load_generation
    };

    let ffmpeg_path = InterfaceConfig::get(cx).background.ffmpeg_path.clone();
    let task = cx.spawn(async move |cx| {
        let probe = cx
            .background_executor()
            .spawn({
                let path = path.clone();
                let ffmpeg_path = ffmpeg_path.clone();
                async move { probe_and_prepare(&path, ffmpeg_path.as_deref()) }
            })
            .await;

        _ = cx.update(|cx| {
            let Some(m) = cx.try_global::<BackgroundManager>() else {
                return;
            };
            if m.load_generation != generation {
                return;
            }

            match probe {
                Ok(PreparedMedia::Static {
                    path,
                    main_image,
                    width,
                    height,
                    blur_source,
                }) => {
                    drop_cached_images(cx);
                    let logical_size = Size {
                        width: DevicePixels(width as i32),
                        height: DevicePixels(height as i32),
                    };
                    let (bg_blur, surface_blur) = current_blur_radii(cx);
                    let m = cx.global_mut::<BackgroundManager>();
                    m.active_file = Some(path);
                    m.media_kind = Some(MediaKind::StaticImage);
                    m.backend_label = Some("Static Image");
                    m.main_frame = Some(BackgroundFrameInfo {
                        image: main_image,
                        logical_size,
                    });
                    m.static_logical_size = Some(logical_size);
                    m.static_blur_source = Some(blur_source);
                    m.last_error = None;
                    m.last_blur_values = (bg_blur, surface_blur);
                    let (old_bg, old_surf) = m.rebuild_static_blurs(bg_blur, surface_blur);
                    if let Some(old) = old_bg {
                        cx.drop_image(old.image, None);
                    }
                    if let Some(old) = old_surf {
                        cx.drop_image(old.image, None);
                    }
                    cx.refresh_windows();
                },
                Ok(PreparedMedia::Animated {
                    path,
                    kind,
                    backend_label,
                    first_image,
                    width,
                    height,
                }) => {
                    drop_cached_images(cx);
                    let logical_size = Size {
                        width: DevicePixels(width as i32),
                        height: DevicePixels(height as i32),
                    };
                    let (bg_blur, surface_blur) = current_blur_radii(cx);
                    let m = cx.global_mut::<BackgroundManager>();
                    m.active_file = Some(path);
                    m.media_kind = Some(kind);
                    m.backend_label = Some(backend_label);
                    m.main_frame = Some(BackgroundFrameInfo {
                        image: first_image,
                        logical_size,
                    });
                    m.static_logical_size = None;
                    m.static_blur_source = None;
                    m.last_error = None;
                    *m.blur_params.blur_radius.lock() = (bg_blur, surface_blur);
                    m.last_blur_values = (bg_blur, surface_blur);
                    update_playback_state(cx);
                    cx.refresh_windows();
                },
                Err(err_msg) => {
                    log::warn!("Custom background fallback to default: {err_msg}");
                    InterfaceConfig::get_mut(cx).background.file_name = None;
                    clear_active_media(cx);
                    if cx.has_global::<BackgroundManager>() {
                        cx.global_mut::<BackgroundManager>().last_error = Some(err_msg);
                    }
                    cx.refresh_windows();
                },
            }
        });
    });

    cx.global_mut::<BackgroundManager>()._load_task = task;
}

impl BackgroundManager {
    fn should_pause(&self) -> bool {
        self.app_quitting
            || self.game_running
            || self.window_minimized
            || self.main_window_hidden.load(Ordering::SeqCst)
    }

    fn rebuild_static_blurs(
        &mut self,
        bg_blur: f32,
        surface_blur: f32,
    ) -> (Option<BackgroundFrameInfo>, Option<BackgroundFrameInfo>) {
        let old_bg = self.blurred_bg_frame.take();
        let old_surf = self.blurred_surface_frame.take();

        let Some((w, h, ref src)) = self.static_blur_source else {
            return (old_bg, old_surf);
        };
        let Some(logical_size) = self.static_logical_size else {
            return (old_bg, old_surf);
        };

        if bg_blur > 0.5
            && let Some(img) = blur::make_blurred_render_image(src, w, h, bg_blur, STATIC_BLUR_PREVIEW_DIM)
        {
            self.blurred_bg_frame = Some(BackgroundFrameInfo {
                image: img,
                logical_size,
            });
        }

        if surface_blur > 0.5
            && let Some(img) =
                blur::make_blurred_render_image(src, w, h, surface_blur.max(bg_blur), STATIC_BLUR_PREVIEW_DIM)
        {
            self.blurred_surface_frame = Some(BackgroundFrameInfo {
                image: img,
                logical_size,
            });
        }

        (old_bg, old_surf)
    }
}

fn current_blur_radii(cx: &App) -> (f32, f32) {
    let cfg = InterfaceConfig::get(cx);
    let max_surface_blur = [
        cfg.surfaces.cards.blur,
        cfg.surfaces.sidebar.blur,
        cfg.surfaces.top_bar.blur,
        cfg.surfaces.modals.blur,
        cfg.surfaces.dropdowns.blur,
        cfg.surfaces.inputs.blur,
    ]
    .into_iter()
    .fold(0.0f32, f32::max);
    (cfg.background.blur, max_surface_blur)
}

fn drop_cached_images(cx: &mut App) {
    if !cx.has_global::<BackgroundManager>() {
        return;
    }
    let (a, b, c) = {
        let m = cx.global_mut::<BackgroundManager>();
        (
            m.main_frame.take(),
            m.blurred_bg_frame.take(),
            m.blurred_surface_frame.take(),
        )
    };
    if let Some(f) = a {
        cx.drop_image(f.image, None);
    }
    if let Some(f) = b {
        cx.drop_image(f.image, None);
    }
    if let Some(f) = c {
        cx.drop_image(f.image, None);
    }
}

fn clear_active_media(cx: &mut App) {
    stop_decoder(cx);
    drop_cached_images(cx);
    if cx.has_global::<BackgroundManager>() {
        let m = cx.global_mut::<BackgroundManager>();
        m.active_file = None;
        m.media_kind = None;
        m.backend_label = None;
        m.static_blur_source = None;
        m.static_logical_size = None;
        m.animated_blur_disabled = false;
        m.blur_params.animated_blur_disabled.store(false, Ordering::SeqCst);
    }
    cx.refresh_windows();
}

fn stop_decoder(cx: &mut App) {
    if cx.has_global::<BackgroundManager>()
        && let Some(decoder) = cx.global_mut::<BackgroundManager>().decoder.take()
    {
        decoder.stop();
    }
}

fn update_playback_state(cx: &mut App) {
    let Some(m) = cx.try_global::<BackgroundManager>() else {
        return;
    };
    let is_animated = matches!(m.media_kind, Some(MediaKind::AnimatedImage | MediaKind::Video));
    if !is_animated || m.active_file.is_none() || m.should_pause() {
        stop_decoder(cx);
        cx.refresh_windows();
        return;
    }

    if m.decoder.is_some() {
        return;
    }

    let Some(path) = m.active_file.clone() else {
        return;
    };
    let Some(kind) = m.media_kind else {
        return;
    };
    let ffmpeg_path = InterfaceConfig::get(cx).background.ffmpeg_path.clone();
    let blur_radius = m.blur_params.blur_radius.clone();
    let animated_blur_disabled = m.blur_params.animated_blur_disabled.clone();
    let last_paint_ms = m.last_paint_ms.clone();
    let startup_epoch = m.startup_epoch;
    last_paint_ms.store(startup_epoch.elapsed().as_millis() as u64, Ordering::Relaxed);

    let stop = Arc::new(AtomicBool::new(false));
    let ffmpeg_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let (tx, rx) = mpsc::sync_channel::<QueuedFrame>(2);

    let worker_stop = stop.clone();
    let worker_ffmpeg_child = ffmpeg_child.clone();
    let join_handle = std::thread::Builder::new()
        .name("pandora-bg-decoder".to_string())
        .spawn(move || {
            run_decoder_loop(
                kind,
                &path,
                ffmpeg_path.as_deref(),
                worker_stop,
                worker_ffmpeg_child,
                tx,
                blur_radius,
                animated_blur_disabled,
            );
        })
        .ok();

    let pump_stop = stop.clone();
    let pump_task = cx.spawn(async move |cx| {
        let mut rx = rx;
        loop {
            if pump_stop.load(Ordering::SeqCst) {
                break;
            }

            let speed = cx.update(|cx| {
                let paused_now = cx
                    .try_global::<BackgroundManager>()
                    .is_none_or(|m| m.should_pause());
                if paused_now || is_app_window_minimized_or_hidden() {
                    if cx.has_global::<BackgroundManager>() {
                        cx.global_mut::<BackgroundManager>().window_minimized =
                            is_app_window_minimized_or_hidden();
                    }
                    return None;
                }

                // Cross-platform paint heartbeat guard: if no window painted for > 650ms,
                // assume the window is hidden/minimized and stop decoding.
                if let Some(m) = cx.try_global::<BackgroundManager>() {
                    let now_ms = m.startup_epoch.elapsed().as_millis() as u64;
                    let last = m.last_paint_ms.load(Ordering::Relaxed);
                    if now_ms.saturating_sub(last) > PAINT_HEARTBEAT_TIMEOUT.as_millis() as u64 {
                        return None;
                    }
                }

                Some(InterfaceConfig::get(cx).background.video_speed.clamp(0.25, 2.0))
            });

            let Some(speed) = speed else {
                _ = cx.update(|cx| stop_decoder(cx));
                break;
            };

            let next_frame = cx
                .background_executor()
                .spawn(async move {
                    let msg = rx.recv().ok();
                    (rx, msg)
                })
                .await;
            rx = next_frame.0;

            let Some(frame) = next_frame.1 else {
                break;
            };
            if pump_stop.load(Ordering::SeqCst) {
                break;
            }

            let delay = Duration::from_secs_f64((frame.duration.as_secs_f64() / speed as f64).clamp(0.008, 2.0));
            let Some(main_img) = blur::bgra_to_render_image(frame.width, frame.height, frame.bgra) else {
                continue;
            };
            let blurred_img = frame
                .blurred_bgra
                .and_then(|(bw, bh, data)| blur::bgra_to_render_image(bw, bh, data));
            let logical_size = Size {
                width: DevicePixels(frame.width as i32),
                height: DevicePixels(frame.height as i32),
            };

            let updated = cx.update(|cx| {
                if !cx.has_global::<BackgroundManager>() {
                    return false;
                }
                let m = cx.global_mut::<BackgroundManager>();
                if m.should_pause() {
                    return false;
                }
                let old_main = m.main_frame.replace(BackgroundFrameInfo {
                    image: main_img,
                    logical_size,
                });
                let old_blur_bg = m.blurred_bg_frame.take();
                let old_blur_surf = m.blurred_surface_frame.take();

                if let Some(blur_img) = blurred_img {
                    let (bg_blur, surface_blur) = current_blur_radii(cx);
                    let m = cx.global_mut::<BackgroundManager>();
                    if bg_blur > 0.5 {
                        m.blurred_bg_frame = Some(BackgroundFrameInfo {
                            image: blur_img.clone(),
                            logical_size,
                        });
                    }
                    if surface_blur > 0.5 {
                        m.blurred_surface_frame = Some(BackgroundFrameInfo {
                            image: blur_img,
                            logical_size,
                        });
                    }
                }

                let m = cx.global_mut::<BackgroundManager>();
                m.backend_label = Some(frame.backend_name);
                if frame.blur_too_slow {
                    m.animated_blur_disabled = true;
                }

                if let Some(old) = old_main {
                    cx.drop_image(old.image, None);
                }
                if let Some(old) = old_blur_bg {
                    cx.drop_image(old.image, None);
                }
                if let Some(old) = old_blur_surf {
                    cx.drop_image(old.image, None);
                }
                cx.refresh_windows();
                true
            });

            if !updated {
                break;
            }

            cx.background_executor().timer(delay).await;
        }
    });

    cx.global_mut::<BackgroundManager>().decoder = Some(ActiveDecoder {
        stop,
        ffmpeg_child,
        join_handle,
        pump_task: Some(pump_task),
    });
}

fn run_decoder_loop(
    kind: MediaKind,
    path: &Path,
    ffmpeg_path: Option<&str>,
    stop: Arc<AtomicBool>,
    ffmpeg_child: Arc<Mutex<Option<Child>>>,
    tx: mpsc::SyncSender<QueuedFrame>,
    blur_radius: Arc<Mutex<(f32, f32)>>,
    animated_blur_disabled: Arc<AtomicBool>,
) {
    let mut slow_blur_streak = 0u32;

    match kind {
        MediaKind::AnimatedImage => {
            let Ok(mut stream) = gif_stream::StreamingAnimatedImage::open(path) else {
                return;
            };
            while !stop.load(Ordering::SeqCst) {
                let Ok(frame) = stream.next_frame() else {
                    break;
                };
                let (blurred_bgra, blur_too_slow) = maybe_blur_animated_frame(
                    &frame.bgra,
                    frame.width,
                    frame.height,
                    &blur_radius,
                    &animated_blur_disabled,
                    &mut slow_blur_streak,
                );
                let msg = QueuedFrame {
                    width: frame.width,
                    height: frame.height,
                    bgra: frame.bgra,
                    blurred_bgra,
                    duration: frame.delay,
                    blur_too_slow,
                    backend_name: "Streaming GIF/WebP",
                };
                if tx.send(msg).is_err() {
                    break;
                }
            }
        },
        MediaKind::Video => {
            let Ok(mut source) = video::open_video_source(path, ffmpeg_path, &ffmpeg_child) else {
                return;
            };
            while !stop.load(Ordering::SeqCst) {
                let Ok(frame) = source.next_frame() else {
                    break;
                };
                let (blurred_bgra, blur_too_slow) = maybe_blur_animated_frame(
                    &frame.bgra,
                    frame.width,
                    frame.height,
                    &blur_radius,
                    &animated_blur_disabled,
                    &mut slow_blur_streak,
                );
                let msg = QueuedFrame {
                    width: frame.width,
                    height: frame.height,
                    bgra: frame.bgra,
                    blurred_bgra,
                    duration: frame.duration,
                    blur_too_slow,
                    backend_name: source.backend_name(),
                };
                if tx.send(msg).is_err() {
                    break;
                }
            }
        },
        MediaKind::StaticImage => {},
    }
}

fn maybe_blur_animated_frame(
    bgra: &[u8],
    width: u32,
    height: u32,
    blur_radius: &Mutex<(f32, f32)>,
    animated_blur_disabled: &AtomicBool,
    slow_blur_streak: &mut u32,
) -> (Option<(u32, u32, Vec<u8>)>, bool) {
    if animated_blur_disabled.load(Ordering::Relaxed) {
        return (None, false);
    }
    let (bg_blur, surface_blur) = *blur_radius.lock();
    let max_blur = bg_blur.max(surface_blur);
    if max_blur <= 0.5 {
        *slow_blur_streak = 0;
        return (None, false);
    }

    let started = Instant::now();
    let (bw, bh, mut scaled) = blur::downscale_bgra(bgra, width, height, ANIMATED_BLUR_DIM);
    let scale = bw as f32 / width.max(1) as f32;
    let scaled_radius = ((max_blur * scale).round() as u32).clamp(1, 20);
    blur::box_blur_bgra(&mut scaled, bw, bh, scaled_radius);

    if started.elapsed() > ANIMATED_BLUR_BUDGET {
        *slow_blur_streak += 1;
        if *slow_blur_streak >= 6 {
            animated_blur_disabled.store(true, Ordering::SeqCst);
            return (None, true);
        }
    } else {
        *slow_blur_streak = 0;
    }

    (Some((bw, bh, scaled)), false)
}

enum PreparedMedia {
    Static {
        path: PathBuf,
        main_image: Arc<RenderImage>,
        width: u32,
        height: u32,
        blur_source: (u32, u32, Vec<u8>),
    },
    Animated {
        path: PathBuf,
        kind: MediaKind,
        backend_label: &'static str,
        first_image: Arc<RenderImage>,
        width: u32,
        height: u32,
    },
}

fn validate_and_copy_background(
    source: &Path,
    launcher_dir: &Path,
    ffmpeg_path: Option<&str>,
) -> Result<(String, PathBuf), String> {
    let meta = std::fs::metadata(source)
        .map_err(|err| format!("Unable to access selected background file: {err}"))?;
    if !meta.is_file() {
        return Err("Selected path is not a file.".to_string());
    }

    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let is_video_ext = matches!(ext.as_str(), "mp4" | "webm" | "mkv" | "mov" | "m4v");
    let max_bytes = if is_video_ext {
        MAX_VIDEO_BYTES
    } else if ext == "gif" {
        MAX_GIF_BYTES
    } else {
        MAX_STATIC_BYTES
    };
    if meta.len() == 0 {
        return Err("Selected background file is empty.".to_string());
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "Selected background is too large ({:.1} MiB; limit is {} MiB).",
            meta.len() as f64 / (1024.0 * 1024.0),
            max_bytes / (1024 * 1024)
        ));
    }

    // Validate & decode first frame BEFORE copying or replacing the current background.
    probe_and_prepare(source, ffmpeg_path)?;

    let bg_dir = launcher_dir.join(BACKGROUNDS_DIR_NAME);
    std::fs::create_dir_all(&bg_dir)
        .map_err(|err| format!("Unable to create backgrounds directory: {err}"))?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let file_ext = if ext.is_empty() { "bin" } else { ext.as_str() };
    let dest_name = format!("bg_{stamp}.{file_ext}");
    let dest_path = bg_dir.join(&dest_name);

    let mut reader = BufReader::new(
        File::open(source).map_err(|err| format!("Unable to read selected file: {err}"))?,
    );
    let mut writer = BufWriter::new(
        File::create(&dest_path).map_err(|err| format!("Unable to save background copy: {err}"))?,
    );
    if let Err(err) = std::io::copy(&mut reader, &mut writer) {
        let _ = std::fs::remove_file(&dest_path);
        return Err(format!("Failed to copy background file: {err}"));
    }

    Ok((dest_name, dest_path))
}

fn probe_and_prepare(path: &Path, ffmpeg_path: Option<&str>) -> Result<PreparedMedia, String> {
    let meta = std::fs::metadata(path)
        .map_err(|err| format!("Background file is missing or unreadable: {err}"))?;

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    // Check image formats via magic bytes first when possible.
    if !matches!(ext.as_str(), "mp4" | "webm" | "mkv" | "mov" | "m4v") {
        let file = File::open(path).map_err(|err| format!("Unable to open file: {err}"))?;
        let mut reader = BufReader::new(file);
        let mut header = [0u8; 32];
        let n = std::io::Read::read(&mut reader, &mut header)
            .map_err(|err| format!("Unable to read file header: {err}"))?;

        if let Ok(format) = image::guess_format(&header[..n]) {
            let max_bytes = if format == ImageFormat::Gif {
                MAX_GIF_BYTES
            } else {
                MAX_STATIC_BYTES
            };
            if meta.len() > max_bytes {
                return Err(format!(
                    "Image file exceeds size limit ({} MiB).",
                    max_bytes / (1024 * 1024)
                ));
            }

            if gif_stream::is_animated_file(path, format)? {
                let mut stream = gif_stream::StreamingAnimatedImage::open(path)?;
                let first = stream.next_frame()?;
                let first_image = blur::bgra_to_render_image(first.width, first.height, first.bgra)
                    .ok_or_else(|| "Unable to create animated image buffer".to_string())?;
                return Ok(PreparedMedia::Animated {
                    path: path.to_path_buf(),
                    kind: MediaKind::AnimatedImage,
                    backend_label: "Streaming GIF/WebP",
                    first_image,
                    width: first.width,
                    height: first.height,
                });
            }

            let file = File::open(path).map_err(|err| format!("Unable to open image: {err}"))?;
            let decoder = image::ImageReader::with_format(BufReader::new(file), format)
                .into_decoder()
                .map_err(|err| format!("Corrupted or unsupported image: {err}"))?;
            let mut img = image::DynamicImage::from_decoder(decoder)
                .map_err(|err| format!("Failed to decode image: {err}"))?;

            let (w, h) = (img.width(), img.height());
            if w == 0 || h == 0 || w > 16384 || h > 16384 {
                return Err(format!("Image dimensions ({w}x{h}) are unsupported."));
            }
            if w.max(h) > MAX_STATIC_DIM {
                img = img.resize(MAX_STATIC_DIM, MAX_STATIC_DIM, FilterType::Triangle);
            }
            let out_w = img.width();
            let out_h = img.height();
            let mut rgba = img.into_rgba8();
            for px in rgba.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            let raw_bgra = rgba.into_raw();
            let (_, _, blur_buf) =
                blur::downscale_bgra(&raw_bgra, out_w, out_h, STATIC_BLUR_PREVIEW_DIM);
            let blur_source = {
                let scale = STATIC_BLUR_PREVIEW_DIM as f32 / out_w.max(out_h).max(1) as f32;
                let bw = if out_w.max(out_h) > STATIC_BLUR_PREVIEW_DIM {
                    ((out_w as f32 * scale).round() as u32).max(1)
                } else {
                    out_w
                };
                let bh = if out_w.max(out_h) > STATIC_BLUR_PREVIEW_DIM {
                    ((out_h as f32 * scale).round() as u32).max(1)
                } else {
                    out_h
                };
                (bw, bh, blur_buf)
            };
            let frame = Frame::new(
                ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(out_w, out_h, raw_bgra)
                    .ok_or_else(|| "Failed to construct static image buffer".to_string())?,
            );
            return Ok(PreparedMedia::Static {
                path: path.to_path_buf(),
                main_image: Arc::new(RenderImage::new([frame])),
                width: out_w,
                height: out_h,
                blur_source,
            });
        }
    }

    if !matches!(ext.as_str(), "mp4" | "webm" | "mkv" | "mov" | "m4v") {
        return Err("Unsupported file format. Supported: PNG, JPG, WebP, GIF, MP4, WebM.".to_string());
    }
    if meta.len() > MAX_VIDEO_BYTES {
        return Err("Video file exceeds 500 MiB size limit.".to_string());
    }

    let kill_handle = Arc::new(Mutex::new(None));
    let mut source = video::open_video_source(path, ffmpeg_path, &kill_handle)?;
    let backend_label = source.backend_name();
    let first = source.next_frame()?;
    drop(source);
    let first_image = blur::bgra_to_render_image(first.width, first.height, first.bgra)
        .ok_or_else(|| "Unable to create video frame buffer".to_string())?;

    Ok(PreparedMedia::Animated {
        path: path.to_path_buf(),
        kind: MediaKind::Video,
        backend_label,
        first_image,
        width: first.width,
        height: first.height,
    })
}

fn cleanup_backgrounds_dir(dir: &Path, keep: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if keep.is_some_and(|k| k == path) {
            continue;
        }
        if path.is_file() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(windows)]
fn is_app_window_minimized_or_hidden() -> bool {
    use windows::Win32::{
        Foundation::{HWND, LPARAM},
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{EnumThreadWindows, IsIconic, IsWindowVisible},
    };
    use windows::core::BOOL;

    struct State {
        any_visible_unminimized: bool,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut State) };
        unsafe {
            if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                state.any_visible_unminimized = true;
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut state = State {
        any_visible_unminimized: false,
    };
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(enum_proc),
            LPARAM(&mut state as *mut State as isize),
        );
    }
    !state.any_visible_unminimized
}

#[cfg(not(windows))]
fn is_app_window_minimized_or_hidden() -> bool {
    false
}

/// Renders the custom background image/GIF/video across its container bounds.
pub struct BackgroundCanvas {
    fit_mode: BackgroundFitMode,
    position_x: f32,
    position_y: f32,
}

impl BackgroundCanvas {
    pub fn from_config(cx: &App) -> Self {
        let cfg = &InterfaceConfig::get(cx).background;
        Self {
            fit_mode: cfg.fit_mode,
            position_x: cfg.position_x,
            position_y: cfg.position_y,
        }
    }
}

impl IntoElement for BackgroundCanvas {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for BackgroundCanvas {
    type RequestLayoutState = ();
    type PrepaintState = Option<BackgroundFrameInfo>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size = Size::full();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if let Some(m) = cx.try_global::<BackgroundManager>() {
            let now_ms = m.startup_epoch.elapsed().as_millis() as u64;
            m.last_paint_ms.store(now_ms, Ordering::Relaxed);
        }
        current_main_frame(cx)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let Some(frame) = prepaint.take() else {
            return;
        };
        let bg_bounds = compute_background_bounds(
            bounds,
            frame.logical_size,
            self.fit_mode,
            self.position_x,
            self.position_y,
        );
        let _ = window.paint_image(bounds, bg_bounds, Corners::default(), frame.image, 0, false);
    }
}

/// Renders the complete background layer (solid base theme backdrop + translucent background
/// media + dim overlay) when a custom background is active, or `Empty` otherwise.
pub fn render_background_layer(cx: &App) -> AnyElement {
    if !is_active(cx) {
        return gpui::Empty.into_any_element();
    }
    let cfg = &InterfaceConfig::get(cx).background;
    let base_bg = SurfaceTheme::get(cx).base_background;

    div()
        .absolute()
        .inset_0()
        .size_full()
        .bg(base_bg)
        .child(
            div()
                .size_full()
                .opacity(cfg.opacity.clamp(0.05, 1.0))
                .child(BackgroundCanvas::from_config(cx)),
        )
        .when(cfg.dim_strength > 0.005, |this| {
            this.child(
                div()
                    .absolute()
                    .inset_0()
                    .size_full()
                    .bg(rgb_u32_to_hsla(cfg.dim_color).alpha(cfg.dim_strength.clamp(0.0, 0.9))),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn stopping_decoder_does_not_wait_for_blocked_worker() {
        let (release_tx, release_rx) = mpsc::channel();
        let (worker_finished_tx, worker_finished_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = release_rx.recv();
            let _ = worker_finished_tx.send(());
        });
        let decoder = ActiveDecoder {
            stop: Arc::new(AtomicBool::new(false)),
            ffmpeg_child: Arc::new(Mutex::new(None)),
            join_handle: Some(worker),
            pump_task: None,
        };
        let (shutdown_tx, shutdown_rx) = mpsc::channel();
        std::thread::spawn(move || {
            decoder.stop();
            let _ = shutdown_tx.send(());
        });

        let shutdown_returned = shutdown_rx.recv_timeout(Duration::from_secs(1)).is_ok();
        let _ = release_tx.send(());
        assert!(shutdown_returned, "decoder shutdown blocked on its worker");
        assert!(worker_finished_rx.recv_timeout(Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn validate_and_copy_handles_valid_and_invalid_inputs() {
        let base = std::env::temp_dir().join("pandora_bg_import_test");
        let _ = std::fs::remove_dir_all(&base);
        let launcher_dir = base.join("launcher");
        let src_dir = base.join("source");
        std::fs::create_dir_all(&launcher_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        // Missing file fails cleanly
        assert!(validate_and_copy_background(&src_dir.join("missing.png"), &launcher_dir, None).is_err());

        // Corrupted file fails cleanly
        let bad_file = src_dir.join("corrupted.png");
        std::fs::write(&bad_file, b"not a valid png").unwrap();
        assert!(validate_and_copy_background(&bad_file, &launcher_dir, None).is_err());

        // Unsupported extension fails cleanly
        let bad_ext = src_dir.join("notes.txt");
        std::fs::write(&bad_ext, b"hello").unwrap();
        assert!(validate_and_copy_background(&bad_ext, &launcher_dir, None).is_err());

        // Missing ffmpeg & invalid video fails cleanly with helpful diagnostic
        let bad_vid = src_dir.join("broken.webm");
        std::fs::write(&bad_vid, b"not a video").unwrap();
        let err = validate_and_copy_background(&bad_vid, &launcher_dir, None).unwrap_err();
        assert!(!err.is_empty());

        // Valid PNG is copied into launcher_dir/backgrounds/
        let good_png = src_dir.join("wall.png");
        let img = ImageBuffer::from_pixel(32, 18, Rgba([10u8, 20, 30, 255]));
        img.save(&good_png).unwrap();

        let (name, copied_path) = validate_and_copy_background(&good_png, &launcher_dir, None).unwrap();
        assert!(copied_path.exists());
        assert!(copied_path.starts_with(launcher_dir.join("backgrounds")));
        assert!(name.ends_with(".png"));

        // Removing original still keeps copied file intact
        std::fs::remove_file(&good_png).unwrap();
        assert!(copied_path.exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
