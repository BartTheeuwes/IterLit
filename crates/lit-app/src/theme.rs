//! LitReader desktop theme tokens, egui visual styling, highlight colors, and badge helpers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::{
    Color32, Context, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId,
    Frame, Margin, RichText, Shadow, Stroke, TextStyle, Theme, Ui, Vec2, Visuals,
    style::{ScrollStyle, Selection, WidgetVisuals, Widgets},
};

static FONTS_INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Install crisp native OS UI font (Segoe UI on Windows, SF/Helvetica on macOS, Inter/DejaVu on Linux)
/// ahead of egui's bundled fonts so text is sharp and Unicode symbols render reliably.
pub fn install_fonts_once(ctx: &Context) {
    if FONTS_INITIALIZED.swap(true, Ordering::AcqRel) {
        return;
    }

    let mut fonts = FontDefinitions::default();

    #[cfg(target_os = "windows")]
    let ui_candidates: &[(&str, &str)] = &[
        ("sys_ui", r"C:\Windows\Fonts\segoeui.ttf"),
        ("sys_sym", r"C:\Windows\Fonts\seguisym.ttf"),
    ];
    #[cfg(target_os = "macos")]
    let ui_candidates: &[(&str, &str)] = &[
        ("sys_ui", "/System/Library/Fonts/SFNS.ttf"),
        ("sys_ui_alt", "/System/Library/Fonts/Supplemental/Arial.ttf"),
    ];
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let ui_candidates: &[(&str, &str)] = &[
        ("sys_ui", "/usr/share/fonts/truetype/inter/Inter-Regular.ttf"),
        ("sys_ui_alt", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
    ];

    let mut installed_primary = false;
    for &(name, path) in ui_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
                if !installed_primary && name.starts_with("sys_ui") {
                    prop.insert(0, name.to_owned());
                    installed_primary = true;
                } else {
                    prop.push(name.to_owned());
                }
            }
        }
    }

    // Also include bundled Hack as a proportional fallback for arrows/box glyphs if no system symbol font exists.
    if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional)
        && !prop.iter().any(|f| f == "Hack")
    {
        prop.push("Hack".to_owned());
    }

    ctx.set_fonts(fonts);
}

/// Semantic color palette matching LitReader's light and dark design tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitPalette {
    pub bg_app: Color32,
    pub bg_surface: Color32,
    pub bg_subtle: Color32,
    pub bg_canvas: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub supp: Color32,
    pub panel: Color32,
    pub acronym: Color32,
    pub citation: Color32,
    pub danger: Color32,
    pub warning: Color32,
}

impl LitPalette {
    /// Light mode palette (`styles.css :root`).
    pub const LIGHT: Self = Self {
        bg_app: Color32::from_rgb(0xf3, 0xf5, 0xf9),        // #f3f5f9
        bg_surface: Color32::from_rgb(0xff, 0xff, 0xff),    // #ffffff
        bg_subtle: Color32::from_rgb(0xf8, 0xfa, 0xfc),     // #f8fafc
        bg_canvas: Color32::from_rgb(0xe5, 0xe9, 0xf0),     // #e5e9f0
        border: Color32::from_rgb(0xdf, 0xe5, 0xef),        // #dfe5ef
        border_strong: Color32::from_rgb(0xc9, 0xd3, 0xe3), // #c9d3e3
        text_primary: Color32::from_rgb(0x0f, 0x17, 0x2a),  // #0f172a
        text_secondary: Color32::from_rgb(0x47, 0x55, 0x69), // #475569
        text_muted: Color32::from_rgb(0x64, 0x74, 0x8b),    // #64748b
        accent: Color32::from_rgb(0x4f, 0x46, 0xe5),        // #4f46e5
        supp: Color32::from_rgb(0x0d, 0x94, 0x88),          // #0d9488
        panel: Color32::from_rgb(0x05, 0x96, 0x69),         // #059669
        acronym: Color32::from_rgb(0xd9, 0x77, 0x06),       // #d97706
        citation: Color32::from_rgb(0x63, 0x66, 0xf1),      // #6366f1
        danger: Color32::from_rgb(0xdc, 0x26, 0x26),        // #dc2626
        warning: Color32::from_rgb(0xd9, 0x77, 0x06),       // #d97706
    };

    /// Dark mode palette (`styles.css [data-theme='dark']`).
    pub const DARK: Self = Self {
        bg_app: Color32::from_rgb(0x0b, 0x11, 0x20),        // #0b1120
        bg_surface: Color32::from_rgb(0x11, 0x18, 0x27),    // #111827
        bg_subtle: Color32::from_rgb(0x1e, 0x29, 0x3b),     // #1e293b
        bg_canvas: Color32::from_rgb(0x09, 0x0e, 0x1a),     // #090e1a
        border: Color32::from_rgb(0x1f, 0x29, 0x37),        // #1f2937
        border_strong: Color32::from_rgb(0x33, 0x41, 0x55), // #334155
        text_primary: Color32::from_rgb(0xf1, 0xf5, 0xf9),  // #f1f5f9
        text_secondary: Color32::from_rgb(0xcb, 0xd5, 0xe1), // #cbd5e1
        text_muted: Color32::from_rgb(0x94, 0xa3, 0xb8),    // #94a3b8
        accent: Color32::from_rgb(0x81, 0x8c, 0xf8),        // #818cf8
        supp: Color32::from_rgb(0x2d, 0xd4, 0xbf),          // #2dd4bf
        panel: Color32::from_rgb(0x34, 0xd3, 0x99),         // #34d399
        acronym: Color32::from_rgb(0xfb, 0xbf, 0x24),       // #fbbf24
        citation: Color32::from_rgb(0xa5, 0xb4, 0xfc),      // #a5b4fc
        danger: Color32::from_rgb(0xf8, 0x71, 0x71),        // #f87171
        warning: Color32::from_rgb(0xfb, 0xbf, 0x24),       // #fbbf24
    };

    /// Soft translucent fill derived from `accent` for active pills and selections.
    #[inline]
    pub fn accent_soft(&self, dark: bool) -> Color32 {
        let a = if dark { 48 } else { 30 };
        Color32::from_rgba_unmultiplied(self.accent.r(), self.accent.g(), self.accent.b(), a)
    }

    /// Subtle surface card frame with rounded corners and crisp border.
    #[allow(dead_code)]
    #[inline]
    pub fn card_frame(&self, dark: bool) -> Frame {
        Frame::new()
            .fill(self.bg_surface)
            .stroke(Stroke::new(1.0, self.border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .shadow(Shadow {
                offset: [0, 2],
                blur: 6,
                spread: 0,
                color: Color32::from_black_alpha(if dark { 44 } else { 14 }),
            })
    }
}

/// Return the light or dark [`LitPalette`].
#[inline]
pub fn palette(dark: bool) -> LitPalette {
    if dark {
        LitPalette::DARK
    } else {
        LitPalette::LIGHT
    }
}

/// Apply LitReader's light or dark visual theme, typography scale, spacing, and shadows to `ctx`.
pub fn apply_theme(ctx: &Context, dark: bool) {
    install_fonts_once(ctx);
    let pal = palette(dark);
    let theme = if dark { Theme::Dark } else { Theme::Light };
    ctx.set_theme(theme);

    let accent_hover = if dark {
        Color32::from_rgb(0x63, 0x66, 0xf1)
    } else {
        Color32::from_rgb(0x43, 0x38, 0xca)
    };
    let hover_bg = if dark {
        Color32::from_rgb(0x26, 0x34, 0x49)
    } else {
        Color32::from_rgb(0xee, 0xf2, 0xf7)
    };
    let active_bg = if dark {
        Color32::from_rgb(0x31, 0x3e, 0x56)
    } else {
        Color32::from_rgb(0xe2, 0xe8, 0xf0)
    };
    let selection_bg = Color32::from_rgba_unmultiplied(
        pal.accent.r(),
        pal.accent.g(),
        pal.accent.b(),
        if dark { 80 } else { 46 },
    );

    let mut visuals = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.dark_mode = dark;
    visuals.override_text_color = None;
    visuals.weak_text_color = Some(pal.text_muted);
    visuals.panel_fill = pal.bg_app;
    visuals.window_fill = pal.bg_surface;
    visuals.window_stroke = Stroke::new(1.0, pal.border);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.window_highlight_topmost = true;
    visuals.faint_bg_color = pal.bg_subtle;
    // Scrollbar track background uses `extreme_bg_color`; inputs explicitly use `text_edit_bg_color`.
    visuals.extreme_bg_color = if dark {
        Color32::from_rgb(0x0f, 0x17, 0x2a)
    } else {
        Color32::from_rgb(0xec, 0xf0, 0xf6)
    };
    visuals.text_edit_bg_color = Some(if dark { pal.bg_canvas } else { pal.bg_surface });
    visuals.code_bg_color = pal.bg_subtle;
    visuals.hyperlink_color = pal.accent;
    visuals.warn_fg_color = pal.warning;
    visuals.error_fg_color = pal.danger;
    visuals.button_frame = true;
    visuals.collapsing_header_frame = false;
    visuals.indent_has_left_vline = true;
    // Disable global grid striping so metadata form grids don't get unintended stripes.
    visuals.striped = false;
    visuals.slider_trailing_fill = true;
    visuals.interact_cursor = Some(CursorIcon::PointingHand);

    visuals.window_shadow = Shadow {
        offset: [0, 8],
        blur: 20,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 92 } else { 28 }),
    };
    visuals.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 14,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 80 } else { 22 }),
    };

    visuals.selection = Selection {
        bg_fill: selection_bg,
        stroke: Stroke::new(1.2, pal.accent),
    };

    let btn_radius = CornerRadius::same(6);
    visuals.widgets = Widgets {
        noninteractive: WidgetVisuals {
            bg_fill: pal.bg_surface,
            weak_bg_fill: pal.bg_surface,
            bg_stroke: Stroke::new(1.0, pal.border),
            corner_radius: btn_radius,
            fg_stroke: Stroke::new(1.0, pal.text_primary),
            expansion: 0.0,
        },
        inactive: WidgetVisuals {
            bg_fill: pal.bg_subtle,
            weak_bg_fill: pal.bg_subtle,
            bg_stroke: Stroke::new(1.0, pal.border_strong),
            corner_radius: btn_radius,
            // Crisp primary text contrast for TextEdit & interactive buttons
            fg_stroke: Stroke::new(1.0, pal.text_primary),
            expansion: 0.0,
        },
        hovered: WidgetVisuals {
            bg_fill: hover_bg,
            weak_bg_fill: hover_bg,
            bg_stroke: Stroke::new(1.0, pal.border_strong),
            corner_radius: btn_radius,
            fg_stroke: Stroke::new(1.25, pal.text_primary),
            expansion: 0.0,
        },
        active: WidgetVisuals {
            bg_fill: active_bg,
            weak_bg_fill: active_bg,
            bg_stroke: Stroke::new(1.25, accent_hover),
            corner_radius: btn_radius,
            fg_stroke: Stroke::new(1.5, pal.text_primary),
            expansion: 0.0,
        },
        open: WidgetVisuals {
            bg_fill: pal.bg_surface,
            weak_bg_fill: hover_bg,
            bg_stroke: Stroke::new(1.25, pal.accent),
            corner_radius: btn_radius,
            fg_stroke: Stroke::new(1.0, pal.text_primary),
            expansion: 0.0,
        },
    };

    ctx.style_mut_of(theme, move |style| {
        style.visuals = visuals.clone();

        style.spacing.item_spacing = Vec2::new(6.0, 5.0);
        style.spacing.button_padding = Vec2::new(8.0, 4.0);
        style.spacing.window_margin = Margin::same(12);
        style.spacing.menu_margin = Margin::same(8);
        style.spacing.interact_size = Vec2::new(32.0, 22.0);
        style.spacing.combo_width = 160.0;
        style.spacing.slider_width = 110.0;
        style.spacing.slider_rail_height = 6.0;

        // Always-visible, sleek medium-slate classic scrollbars (never invisible 2px floating bars,
        // and never harsh jet-black thumbs).
        let mut scroll = ScrollStyle::solid();
        scroll.bar_width = 9.0;
        scroll.handle_min_length = 28.0;
        scroll.bar_inner_margin = 3.0;
        scroll.bar_outer_margin = 2.0;
        scroll.foreground_color = true;
        scroll.dormant_handle_opacity = 0.32;
        scroll.active_handle_opacity = 0.54;
        scroll.interact_handle_opacity = 0.72;
        scroll.dormant_background_opacity = 0.55;
        scroll.active_background_opacity = 0.85;
        style.spacing.scroll = scroll;

        let text_styles: BTreeMap<TextStyle, FontId> = [
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(12.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(12.0, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(16.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace)),
        ]
        .into();
        style.text_styles = text_styles;
    });
}

/// Map a named highlight color (`yellow`, `green`, `blue`, `pink`, `orange`, `purple`)
/// to an `egui::Color32` with the requested `alpha`.
pub fn highlight_color32(name: &str, alpha: u8) -> Color32 {
    let (r, g, b) = match name.trim().to_ascii_lowercase().as_str() {
        "green" => (0x86, 0xef, 0xac),  // #86efac
        "blue" => (0x93, 0xc5, 0xfd),   // #93c5fd
        "pink" => (0xf9, 0xa8, 0xd4),   // #f9a8d4
        "orange" => (0xfd, 0xba, 0x74), // #fdba74
        "purple" => (0xc4, 0xb5, 0xfd), // #c4b5fd
        _ => (0xfd, 0xe0, 0x47),        // #fde047 yellow (default)
    };
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

/// Render a compact rounded pill badge with foreground text color `fg` and fill `bg`.
///
/// Measures and allocates the exact pill size in a single `allocate_exact_size` call so
/// `egui::Ui::horizontal_wrapped` wraps pills cleanly onto the next row without overflowing.
pub fn pill_badge(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let border_col = Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 64);
    let pad = Vec2::new(8.0, 2.0);
    let max_text_w = (ui.max_rect().width() - pad.x * 2.0 - 2.0).max(40.0);
    let galley = egui::WidgetText::from(RichText::new(text).color(fg).size(11.0).strong())
        .into_galley(ui, Some(egui::TextWrapMode::Truncate), max_text_w, TextStyle::Small);
    let size = Vec2::new(
        (galley.size().x + pad.x * 2.0 + 2.0).ceil(),
        (galley.size().y + pad.y * 2.0 + 2.0).ceil(),
    );
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect(
            rect,
            CornerRadius::same(12),
            bg,
            Stroke::new(1.0, border_col),
            egui::StrokeKind::Inside,
        );
        let text_pos = egui::Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, fg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_and_dark_palette_tokens_match_spec() {
        let light = palette(false);
        assert_eq!(light.bg_app, Color32::from_rgb(0xf3, 0xf5, 0xf9));
        assert_eq!(light.bg_surface, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(light.bg_subtle, Color32::from_rgb(0xf8, 0xfa, 0xfc));
        assert_eq!(light.bg_canvas, Color32::from_rgb(0xe5, 0xe9, 0xf0));
        assert_eq!(light.border, Color32::from_rgb(0xdf, 0xe5, 0xef));
        assert_eq!(light.border_strong, Color32::from_rgb(0xc9, 0xd3, 0xe3));
        assert_eq!(light.text_primary, Color32::from_rgb(0x0f, 0x17, 0x2a));
        assert_eq!(light.text_secondary, Color32::from_rgb(0x47, 0x55, 0x69));
        assert_eq!(light.text_muted, Color32::from_rgb(0x64, 0x74, 0x8b));
        assert_eq!(light.accent, Color32::from_rgb(0x4f, 0x46, 0xe5));
        assert_eq!(light.supp, Color32::from_rgb(0x0d, 0x94, 0x88));
        assert_eq!(light.panel, Color32::from_rgb(0x05, 0x96, 0x69));
        assert_eq!(light.acronym, Color32::from_rgb(0xd9, 0x77, 0x06));
        assert_eq!(light.citation, Color32::from_rgb(0x63, 0x66, 0xf1));
        assert_eq!(light.danger, Color32::from_rgb(0xdc, 0x26, 0x26));
        assert_eq!(light.warning, Color32::from_rgb(0xd9, 0x77, 0x06));

        let dark = palette(true);
        assert_eq!(dark.bg_app, Color32::from_rgb(0x0b, 0x11, 0x20));
        assert_eq!(dark.bg_surface, Color32::from_rgb(0x11, 0x18, 0x27));
        assert_eq!(dark.bg_subtle, Color32::from_rgb(0x1e, 0x29, 0x3b));
        assert_eq!(dark.bg_canvas, Color32::from_rgb(0x09, 0x0e, 0x1a));
        assert_eq!(dark.border, Color32::from_rgb(0x1f, 0x29, 0x37));
        assert_eq!(dark.border_strong, Color32::from_rgb(0x33, 0x41, 0x55));
        assert_eq!(dark.text_primary, Color32::from_rgb(0xf1, 0xf5, 0xf9));
        assert_eq!(dark.text_secondary, Color32::from_rgb(0xcb, 0xd5, 0xe1));
        assert_eq!(dark.text_muted, Color32::from_rgb(0x94, 0xa3, 0xb8));
        assert_eq!(dark.accent, Color32::from_rgb(0x81, 0x8c, 0xf8));
        assert_eq!(dark.supp, Color32::from_rgb(0x2d, 0xd4, 0xbf));
        assert_eq!(dark.panel, Color32::from_rgb(0x34, 0xd3, 0x99));
        assert_eq!(dark.acronym, Color32::from_rgb(0xfb, 0xbf, 0x24));
        assert_eq!(dark.citation, Color32::from_rgb(0xa5, 0xb4, 0xfc));
        assert_eq!(dark.danger, Color32::from_rgb(0xf8, 0x71, 0x71));
        assert_eq!(dark.warning, Color32::from_rgb(0xfb, 0xbf, 0x24));
    }

    #[test]
    fn highlight_colors_map_all_named_swatches_and_fallback() {
        assert_eq!(
            highlight_color32("yellow", 255),
            Color32::from_rgb(0xfd, 0xe0, 0x47)
        );
        assert_eq!(
            highlight_color32("GREEN", 255),
            Color32::from_rgb(0x86, 0xef, 0xac)
        );
        assert_eq!(
            highlight_color32("blue", 255),
            Color32::from_rgb(0x93, 0xc5, 0xfd)
        );
        assert_eq!(
            highlight_color32("pink", 255),
            Color32::from_rgb(0xf9, 0xa8, 0xd4)
        );
        assert_eq!(
            highlight_color32("orange", 255),
            Color32::from_rgb(0xfd, 0xba, 0x74)
        );
        assert_eq!(
            highlight_color32("purple", 255),
            Color32::from_rgb(0xc4, 0xb5, 0xfd)
        );
        assert_eq!(
            highlight_color32("unknown", 120),
            highlight_color32("yellow", 120)
        );
        assert_eq!(highlight_color32("blue", 128).a(), 128);
    }

    #[test]
    fn apply_theme_updates_egui_context_for_both_modes() {
        let ctx = Context::default();
        apply_theme(&ctx, false);
        assert_eq!(ctx.theme(), Theme::Light);
        assert!(!ctx.global_style().visuals.dark_mode);
        assert_eq!(ctx.global_style().visuals.panel_fill, LitPalette::LIGHT.bg_app);

        apply_theme(&ctx, true);
        assert_eq!(ctx.theme(), Theme::Dark);
        assert!(ctx.global_style().visuals.dark_mode);
        assert_eq!(ctx.global_style().visuals.panel_fill, LitPalette::DARK.bg_app);

        // Verify pill_badge renders cleanly inside an egui pass.
        let pal = palette(true);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                pill_badge(ui, "Key Finding", pal.accent, pal.accent_soft(true));
            });
        });
        assert!(!out.shapes.is_empty());
        out.textures_delta.clear();
    }
}
