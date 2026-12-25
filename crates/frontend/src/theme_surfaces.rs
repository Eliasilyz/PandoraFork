use gpui::{
    AnyElement, App, Bounds, Corners, DevicePixels, Element, ElementId, Global, GlobalElementId,
    Hsla, InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, Size, Style, Styled,
    Window, fill, point, px, size,
};
use gpui_component::{ActiveTheme, Theme, dialog::Dialog};

use crate::{
    background::{self, BackgroundFrameInfo},
    interface_config::{BackgroundFitMode, InterfaceConfig, SurfaceKind, SurfaceStyleConfig},
};

#[derive(Clone, Debug)]
pub struct ResolvedSurfaceStyle {
    pub bg: Hsla,
    pub border: Hsla,
    pub blur: f32,
    pub show_border: bool,
}

#[derive(Clone, Debug)]
pub struct SurfaceTheme {
    pub base_background: Hsla,
    pub cards: ResolvedSurfaceStyle,
    pub sidebar: ResolvedSurfaceStyle,
    pub top_bar: ResolvedSurfaceStyle,
    pub modals: ResolvedSurfaceStyle,
    pub dropdowns: ResolvedSurfaceStyle,
    pub inputs: ResolvedSurfaceStyle,
    pub any_surface_blur: bool,
}

impl Global for SurfaceTheme {}

impl Default for SurfaceTheme {
    fn default() -> Self {
        let default_style = ResolvedSurfaceStyle {
            bg: gpui::hsla(0.0, 0.0, 0.04, 1.0),
            border: gpui::hsla(0.0, 0.0, 0.15, 1.0),
            blur: 0.0,
            show_border: true,
        };
        Self {
            base_background: gpui::hsla(0.0, 0.0, 0.04, 1.0),
            cards: default_style.clone(),
            sidebar: default_style.clone(),
            top_bar: default_style.clone(),
            modals: default_style.clone(),
            dropdowns: default_style.clone(),
            inputs: default_style,
            any_surface_blur: false,
        }
    }
}

impl SurfaceTheme {
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn try_get(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    pub fn surface(&self, kind: SurfaceKind) -> &ResolvedSurfaceStyle {
        match kind {
            SurfaceKind::Cards => &self.cards,
            SurfaceKind::Sidebar => &self.sidebar,
            SurfaceKind::TopBar => &self.top_bar,
            SurfaceKind::Modals => &self.modals,
            SurfaceKind::Dropdowns => &self.dropdowns,
            SurfaceKind::Inputs => &self.inputs,
        }
    }
}

pub fn rgb_u32_to_hsla(rgb: u32) -> Hsla {
    gpui::rgb(rgb).into()
}

pub fn hsla_to_rgb_u32(color: Hsla) -> u32 {
    let rgba = color.to_rgb();
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 16) | (g << 8) | b
}

/// Keeps custom surface tints within a readable lightness range for the active theme mode.
fn clamp_surface_color(mut color: Hsla, is_dark: bool) -> Hsla {
    if is_dark {
        color.l = color.l.clamp(0.02, 0.36);
    } else {
        color.l = color.l.clamp(0.64, 0.98);
    }
    color
}

fn resolve_surface(
    cfg: &SurfaceStyleConfig,
    kind: SurfaceKind,
    default_bg: Hsla,
    default_border: Hsla,
    is_dark: bool,
) -> ResolvedSurfaceStyle {
    let base = cfg
        .color
        .map(rgb_u32_to_hsla)
        .unwrap_or(default_bg);
    let clamped_color = clamp_surface_color(base, is_dark);
    let opacity = cfg.opacity.clamp(kind.min_opacity(), 1.0);
    let bg = clamped_color.alpha(opacity);
    let border = if cfg.show_border {
        default_border
    } else {
        Hsla::transparent_black()
    };

    ResolvedSurfaceStyle {
        bg,
        border,
        blur: cfg.blur.clamp(0.0, 30.0),
        show_border: cfg.show_border,
    }
}

/// Applies user-configured surface customizations onto the shared `gpui_component::Theme`
/// variables and returns the resolved `SurfaceTheme` snapshot.
pub fn apply_to_theme(config: &InterfaceConfig, theme: &mut Theme) -> SurfaceTheme {
    let is_dark = theme.is_dark();
    let base_background = theme.colors.background.alpha(1.0);
    let base_border = theme.colors.border;

    let cards = resolve_surface(
        &config.surfaces.cards,
        SurfaceKind::Cards,
        theme.colors.tiles,
        base_border,
        is_dark,
    );
    let sidebar = resolve_surface(
        &config.surfaces.sidebar,
        SurfaceKind::Sidebar,
        theme.colors.sidebar,
        theme.colors.sidebar_border,
        is_dark,
    );
    let top_bar = resolve_surface(
        &config.surfaces.top_bar,
        SurfaceKind::TopBar,
        theme.colors.title_bar,
        theme.colors.title_bar_border,
        is_dark,
    );
    let modals = resolve_surface(
        &config.surfaces.modals,
        SurfaceKind::Modals,
        theme.colors.background,
        base_border,
        is_dark,
    );
    let dropdowns = resolve_surface(
        &config.surfaces.dropdowns,
        SurfaceKind::Dropdowns,
        theme.colors.popover,
        base_border,
        is_dark,
    );
    let inputs = resolve_surface(
        &config.surfaces.inputs,
        SurfaceKind::Inputs,
        theme.colors.input,
        theme.colors.input,
        is_dark,
    );

    // Project surface settings onto shared gpui-component ThemeColor and ThemeTokens.
    theme.colors.group_box = cards.bg;
    theme.colors.tiles = cards.bg;
    theme.colors.table = cards.bg;
    theme.colors.table_head = cards.bg;
    theme.colors.table_foot = cards.bg;
    theme.colors.tab_bar = top_bar.bg;
    theme.colors.tab_bar_segmented = top_bar.bg;
    theme.tokens.tiles = cards.bg.into();
    theme.tokens.table = cards.bg.into();
    theme.tokens.table_head = cards.bg.into();
    theme.tokens.table_foot = cards.bg.into();
    theme.tokens.tab_bar = top_bar.bg.into();
    theme.tokens.tab_bar_segmented = top_bar.bg.into();
    if !cards.show_border {
        theme.colors.table_row_border = Hsla::transparent_black();
    }

    theme.colors.sidebar = sidebar.bg;
    theme.colors.sidebar_border = sidebar.border;

    theme.colors.title_bar = top_bar.bg;
    theme.colors.title_bar_border = top_bar.border;

    theme.tokens.background = modals.bg.into();

    theme.colors.popover = dropdowns.bg;
    theme.tokens.popover = dropdowns.bg.into();
    theme.colors.list = Hsla::transparent_black();
    theme.tokens.list = Hsla::transparent_black().into();

    if config.background.file_name.is_some() {
        let hover_alpha = (cards.bg.a * 0.65).clamp(0.18, 0.72);
        let active_alpha = (cards.bg.a * 0.85).clamp(0.28, 0.82);
        theme.colors.list_hover = theme.colors.list_hover.alpha(hover_alpha);
        theme.colors.list_active = theme.colors.list_active.alpha(active_alpha);
        let sidebar_accent_alpha = sidebar.bg.a.clamp(0.42, 0.90);
        theme.colors.sidebar_accent = theme.colors.sidebar_accent.alpha(sidebar_accent_alpha);
    }

    // Ensure secondary text stays legible over translucent surfaces in both dark and light modes.
    let min_muted_alpha = 0.88;
    if theme.colors.muted_foreground.a < min_muted_alpha {
        theme.colors.muted_foreground = theme.colors.muted_foreground.alpha(min_muted_alpha);
    }

    // Ensure switches remain visible against translucent panels in both dark and light modes.
    if theme.colors.switch.a < 0.85 {
        theme.colors.switch = theme.colors.switch.alpha(0.85);
    }
    if is_dark && theme.colors.switch.l < 0.28 {
        theme.colors.switch.l = 0.28;
    } else if !is_dark && theme.colors.switch.l > 0.72 {
        theme.colors.switch.l = 0.72;
    }
    theme.colors.switch_thumb = theme.colors.switch_thumb.alpha(1.0);
    theme.tokens.switch = theme.colors.switch.into();
    theme.tokens.switch_thumb = theme.colors.switch_thumb.into();

    // `Theme::input_background` mixes `theme.input` with `transparent` at factor 0.3 in dark mode,
    // which reduces alpha by ~30%. Compensate input alpha while keeping borders crisp.
    let compensated_alpha = if is_dark {
        (inputs.bg.a / 0.7).clamp(0.0, 1.0)
    } else {
        inputs.bg.a
    };
    theme.colors.input = if inputs.show_border {
        inputs.bg.alpha(compensated_alpha)
    } else {
        inputs.bg.alpha(compensated_alpha * 0.5)
    };

    let any_surface_blur = [
        cards.blur,
        sidebar.blur,
        top_bar.blur,
        modals.blur,
        dropdowns.blur,
        inputs.blur,
    ]
    .into_iter()
    .any(|b| b > 0.5);

    SurfaceTheme {
        base_background,
        cards,
        sidebar,
        top_bar,
        modals,
        dropdowns,
        inputs,
        any_surface_blur,
    }
}

/// Computes the destination bounds for the background media inside `container`,
/// matching the active fit mode and focal position (`0.0..=1.0`).
pub fn compute_background_bounds(
    container: Bounds<Pixels>,
    image_size: Size<DevicePixels>,
    fit_mode: BackgroundFitMode,
    pos_x: f32,
    pos_y: f32,
) -> Bounds<Pixels> {
    let img_w = (u32::from(image_size.width)).max(1) as f32;
    let img_h = (u32::from(image_size.height)).max(1) as f32;
    let box_w = container.size.width.as_f32().max(1.0);
    let box_h = container.size.height.as_f32().max(1.0);
    let px_x = pos_x.clamp(0.0, 1.0);
    let px_y = pos_y.clamp(0.0, 1.0);

    let (draw_w, draw_h) = match fit_mode {
        BackgroundFitMode::Stretch => (box_w, box_h),
        BackgroundFitMode::Cover => {
            let scale = (box_w / img_w).max(box_h / img_h);
            (img_w * scale, img_h * scale)
        },
        BackgroundFitMode::Contain => {
            let scale = (box_w / img_w).min(box_h / img_h);
            (img_w * scale, img_h * scale)
        },
        BackgroundFitMode::Center => (img_w, img_h),
    };

    let origin_x = container.origin.x.as_f32() + (box_w - draw_w) * px_x;
    let origin_y = container.origin.y.as_f32() + (box_h - draw_h) * px_y;

    Bounds {
        origin: point(px(origin_x), px(origin_y)),
        size: size(px(draw_w), px(draw_h)),
    }
}

/// Paints the shared pre-blurred background image aligned to the viewport behind a translucent
/// surface. Does nothing when no custom background is active or blur is 0.
pub struct SurfaceBackdrop {
    kind: SurfaceKind,
    corner_radii: Corners<Pixels>,
}

impl SurfaceBackdrop {
    pub fn new(kind: SurfaceKind) -> Self {
        Self {
            kind,
            corner_radii: Corners::default(),
        }
    }

    pub fn rounded(mut self, radius: Pixels) -> Self {
        self.corner_radii = Corners::all(radius);
        self
    }
}

impl IntoElement for SurfaceBackdrop {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SurfaceBackdrop {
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
        style.position = gpui::Position::Absolute;
        style.inset = gpui::Edges::all(px(0.0).into());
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
        let Some(surface_theme) = SurfaceTheme::try_get(cx) else {
            return None;
        };
        let style = surface_theme.surface(self.kind);
        if style.blur <= 0.5 || style.bg.a >= 0.995 {
            return None;
        }
        background::current_blurred_frame(cx)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(frame) = prepaint.take() else {
            return;
        };
        let Some(surface_theme) = SurfaceTheme::try_get(cx) else {
            return;
        };
        let surface = surface_theme.surface(self.kind).clone();
        let base_background = surface_theme.base_background;
        let cfg = &InterfaceConfig::get(cx).background;
        let viewport = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: window.viewport_size(),
        };
        let bg_bounds = compute_background_bounds(
            viewport,
            frame.logical_size,
            cfg.fit_mode,
            cfg.position_x,
            cfg.position_y,
        );
        let _ = window.paint_image(
            bounds,
            bg_bounds,
            self.corner_radii,
            frame.image,
            0,
            false,
        );

        // Composite the background opacity, dim overlay, and surface tint on top of the
        // blurred frame so blurred surfaces match unblurred surfaces exactly.
        let bg_opacity = cfg.opacity.clamp(0.05, 1.0);
        if bg_opacity < 0.999 {
            window.paint_quad(
                fill(bounds, base_background.alpha(1.0 - bg_opacity))
                    .corner_radii(self.corner_radii),
            );
        }
        let dim_strength = cfg.dim_strength.clamp(0.0, 0.9);
        if dim_strength > 0.005 {
            window.paint_quad(
                fill(bounds, rgb_u32_to_hsla(cfg.dim_color).alpha(dim_strength))
                    .corner_radii(self.corner_radii),
            );
        }
        if surface.bg.a > 0.001 {
            window.paint_quad(
                fill(bounds, surface.bg).corner_radii(self.corner_radii),
            );
        }
    }
}

/// Returns whether a surface of the given `kind` should render a `SurfaceBackdrop`
/// (blurred background frame with composited tint) instead of a plain `.bg(...)` fill.
pub fn should_use_backdrop(kind: SurfaceKind, cx: &App) -> bool {
    let Some(surface_theme) = SurfaceTheme::try_get(cx) else {
        return false;
    };
    let surface = surface_theme.surface(kind);
    surface.blur > 0.5 && background::is_active(cx) && surface.bg.a < 0.995
}

/// Applies customized surface styling (background, optional border, and shared
/// blurred backdrop when active) to a `Div` container.
pub fn style_surface(div: gpui::Div, kind: SurfaceKind, radius: Pixels, cx: &App) -> gpui::Div {
    let surface = SurfaceTheme::get(cx).surface(kind).clone();
    let use_backdrop = should_use_backdrop(kind, cx);
    let mut styled = div.relative().rounded(radius);
    if use_backdrop {
        styled = styled.child(SurfaceBackdrop::new(kind).rounded(radius));
    } else {
        styled = styled.bg(surface.bg);
    }
    if surface.show_border {
        styled = styled.border_1().border_color(surface.border);
    } else {
        styled = styled.border_0();
    }
    styled
}

/// Applies customized `cards` surface styling (background, optional border, and shared
/// blurred backdrop when active) to a `Div` container.
pub fn style_card(div: gpui::Div, radius: Pixels, cx: &App) -> gpui::Div {
    style_surface(div, SurfaceKind::Cards, radius, cx)
}

/// Returns `(background, border)` colors for elevated list rows inside a card panel
/// (such as Quickplay servers and worlds rows), derived from the shared theme surface.
pub fn card_row_colors(cx: &App) -> (Hsla, Hsla) {
    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let surface = &SurfaceTheme::get(cx).cards;
    // Keep rows clearly separated from both the outer card and busy background images.
    let min_alpha = if background::is_active(cx) {
        surface.bg.a.max(0.76)
    } else {
        surface.bg.a
    };
    let mut bg = surface.bg.alpha(min_alpha.clamp(0.0, 1.0));
    if is_dark {
        bg.l = (bg.l + 0.045).clamp(0.06, 0.24);
    } else {
        bg.l = (bg.l - 0.035).clamp(0.84, 0.98);
    }
    let border = if is_dark {
        gpui::hsla(0.0, 0.0, 1.0, 0.14)
    } else {
        gpui::hsla(0.0, 0.0, 0.0, 0.14)
    };
    (bg, border)
}

/// Returns a translucent hover background color derived from the shared `cards` surface.
pub fn card_hover_bg(cx: &App) -> Hsla {
    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let surface = &SurfaceTheme::get(cx).cards;
    if !background::is_active(cx) {
        return theme.secondary_hover;
    }
    let mut bg = surface.bg;
    if is_dark {
        bg.l = (bg.l + 0.09).clamp(0.10, 0.34);
    } else {
        bg.l = (bg.l - 0.07).clamp(0.76, 0.94);
    }
    bg.alpha((surface.bg.a + 0.12).clamp(0.24, 0.88))
}

/// Returns `(background, border)` colors for selected card items (such as selected skins
/// and capes), preserving a visible highlight without becoming fully opaque.
pub fn card_selected_colors(cx: &App) -> (Hsla, Hsla) {
    let theme = cx.theme();
    let border = theme.list_active_border;
    if !background::is_active(cx) {
        return (theme.list_active, border);
    }
    let surface = &SurfaceTheme::get(cx).cards;
    let alpha = (surface.bg.a + 0.16).clamp(0.32, 0.88);
    (theme.list_active.alpha(alpha), border)
}

/// Returns a background color for badges and fallback icon tiles derived from the shared
/// `cards` surface when a custom background is active, or `theme.secondary` otherwise.
pub fn card_badge_bg(cx: &App) -> Hsla {
    let theme = cx.theme();
    if !background::is_active(cx) {
        return theme.secondary;
    }
    let surface = &SurfaceTheme::get(cx).cards;
    let mut bg = surface.bg;
    if theme.is_dark() {
        bg.l = (bg.l + 0.06).clamp(0.08, 0.28);
    } else {
        bg.l = (bg.l - 0.05).clamp(0.80, 0.96);
    }
    bg.alpha(surface.bg.a.clamp(0.35, 0.92))
}

/// Returns a translucent skeleton placeholder color derived from the shared theme.
pub fn card_skeleton_bg(cx: &App) -> Hsla {
    let theme = cx.theme();
    if !background::is_active(cx) {
        return theme.secondary_foreground.opacity(0.65);
    }
    let surface = &SurfaceTheme::get(cx).cards;
    theme.secondary_foreground.alpha((surface.bg.a * 0.45).clamp(0.18, 0.45))
}

/// Returns `(background, border, foreground)` colors for disabled buttons so they remain
/// legible over both dark and bright custom backgrounds.
pub fn disabled_button_colors(cx: &App) -> (Hsla, Hsla, Hsla) {
    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let surface = &SurfaceTheme::get(cx).cards;
    if is_dark {
        let mut bg = surface.bg;
        bg.l = (bg.l + 0.08).clamp(0.14, 0.28);
        bg = bg.alpha(bg.a.max(0.78));
        let border = gpui::hsla(0.0, 0.0, 1.0, 0.22);
        let fg = theme.foreground.alpha(0.68);
        (bg, border, fg)
    } else {
        let mut bg = surface.bg;
        bg.l = (bg.l - 0.08).clamp(0.78, 0.92);
        bg = bg.alpha(bg.a.max(0.85));
        let border = gpui::hsla(0.0, 0.0, 0.0, 0.22);
        let fg = theme.foreground.alpha(0.68);
        (bg, border, fg)
    }
}

/// Returns a legible foreground color for disabled icon buttons.
pub fn disabled_icon_color(cx: &App) -> Hsla {
    let theme = cx.theme();
    theme.foreground.alpha(0.45)
}

/// Applies a legible surface-backed style to an active `TabBar` container so underline
/// tab bars match the shared `TopBar` surface color, opacity, border, and optional blur.
pub fn style_tab_bar(div: gpui::Div, radius: Option<Pixels>, cx: &App) -> gpui::Div {
    let surface = SurfaceTheme::get(cx).top_bar.clone();
    let use_backdrop = should_use_backdrop(SurfaceKind::TopBar, cx);
    let corner = radius.unwrap_or(px(0.0));
    let mut styled = div.relative();
    if let Some(r) = radius {
        styled = styled.rounded(r);
    }
    if use_backdrop {
        styled = styled.child(SurfaceBackdrop::new(SurfaceKind::TopBar).rounded(corner));
    } else {
        styled = styled.bg(surface.bg);
    }
    if surface.show_border {
        styled = styled.border_b_1().border_color(surface.border);
    }
    styled
}

/// Returns `(background, foreground)` colors for text search highlights derived from the active theme.
pub fn search_highlight_colors(cx: &App) -> (Hsla, Hsla) {
    let theme = cx.theme();
    let bg = theme.yellow;
    let fg = if bg.l > 0.55 {
        if theme.is_dark() {
            theme.background.alpha(1.0)
        } else {
            theme.foreground.alpha(1.0)
        }
    } else if theme.is_dark() {
        theme.foreground.alpha(1.0)
    } else {
        theme.background.alpha(1.0)
    };
    (bg, fg)
}

/// Ensures a dialog stays within the current window viewport so its title and footer
/// remain visible and its body scrolls on small screens.
pub fn constrain_dialog_to_window(dialog: Dialog, window: &Window) -> Dialog {
    let viewport = window.viewport_size();
    let margin_top = (viewport.height * 0.06).max(px(16.0)).min(px(48.0));
    let max_height = (viewport.height - margin_top - px(16.0)).max(px(120.0));
    let max_width = (viewport.width - px(32.0)).max(px(240.0));

    let dialog = dialog.margin_top(margin_top);
    let dialog = gpui::Styled::max_h(dialog, max_height);
    gpui::Styled::max_w(dialog, max_width)
}

/// Applies customized `modals` surface styling onto a `gpui_component::dialog::Dialog`.
pub fn style_dialog(dialog: Dialog, cx: &App) -> Dialog {
    let surface = SurfaceTheme::get(cx).modals.clone();
    let styled = gpui::Styled::bg(dialog, surface.bg);
    if surface.show_border {
        gpui::Styled::border_color(gpui::Styled::border_1(styled), surface.border)
    } else {
        gpui::Styled::border_0(styled)
    }
}

/// Returns the modal surface backdrop child element if modal blur is enabled and a background is active.
pub fn modal_backdrop_element(cx: &App) -> Option<AnyElement> {
    let surface = SurfaceTheme::try_get(cx)?;
    if surface.modals.blur > 0.5 && background::is_active(cx) && surface.modals.bg.a < 0.995 {
        Some(
            SurfaceBackdrop::new(SurfaceKind::Modals)
                .rounded(cx.theme().radius_lg)
                .into_any_element(),
        )
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_bounds_supports_all_fit_modes_and_positions() {
        let container = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1000.0), px(500.0)),
        };
        let img = size(DevicePixels(1000), DevicePixels(1000));

        let cover_top = compute_background_bounds(container, img, BackgroundFitMode::Cover, 0.5, 0.0);
        assert_eq!(cover_top.size, size(px(1000.0), px(1000.0)));
        assert_eq!(cover_top.origin, point(px(0.0), px(0.0)));

        let cover_bottom = compute_background_bounds(container, img, BackgroundFitMode::Cover, 0.5, 1.0);
        assert_eq!(cover_bottom.origin, point(px(0.0), px(-500.0)));

        let contain_right = compute_background_bounds(container, img, BackgroundFitMode::Contain, 1.0, 0.5);
        assert_eq!(contain_right.size, size(px(500.0), px(500.0)));
        assert_eq!(contain_right.origin, point(px(500.0), px(0.0)));

        let stretch = compute_background_bounds(container, img, BackgroundFitMode::Stretch, 0.2, 0.8);
        assert_eq!(stretch, container);

        let center = compute_background_bounds(container, size(DevicePixels(200), DevicePixels(100)), BackgroundFitMode::Center, 0.5, 0.5);
        assert_eq!(center.origin, point(px(400.0), px(200.0)));
        assert_eq!(center.size, size(px(200.0), px(100.0)));
    }

    #[test]
    fn apply_to_theme_projects_surface_tokens_and_clamps_dark_lightness() {
        let mut cfg = InterfaceConfig::default();
        cfg.surfaces.sidebar.color = Some(0xFFFFFF); // bright white should be clamped for dark mode readability
        cfg.surfaces.sidebar.show_border = false;
        cfg.surfaces.cards.opacity = 0.6;
        cfg.surfaces.modals.opacity = 0.8;

        let mut theme = Theme::default();
        theme.mode = gpui_component::ThemeMode::Dark;

        let resolved = apply_to_theme(&cfg, &mut theme);
        assert!(resolved.sidebar.bg.l <= 0.361);
        assert_eq!(resolved.sidebar.border, Hsla::transparent_black());
        assert_eq!(theme.colors.sidebar_border, Hsla::transparent_black());
        assert!((resolved.cards.bg.a - 0.6).abs() < 0.01);
        assert!((theme.tokens.background.color.a - 0.8).abs() < 0.01);
    }
}
