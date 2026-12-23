//! Crisp Lucide-style vector stroke icons rendered with `egui::Painter`.
//!
//! Eliminates missing-glyph replacement boxes (`☐`) and inconsistent monochrome emoji
//! across Windows, macOS, and Linux at any DPI scale.

use std::f32::consts::PI;

use egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Stroke,
    Ui, Vec2, pos2, vec2,
};

use crate::theme;

/// Vector icons matching the Lucide icons used in the original LitReader UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    BookOpen,
    Library,
    Network,
    Highlighter,
    FileText,
    Paperclip,
    Plus,
    Close,
    Search,
    Sun,
    Moon,
    Upload,
    FileUp,
    Star,
    StarFilled,
    AlertCircle,
    AlertTriangle,
    Download,
    Folder,
    FolderPlus,
    Sparkles,
    Tag,
    ShieldAlert,
    GitMerge,
    FolderOpen,
    Settings,
    Globe,
    ExternalLink,
    Trash,
    Copy,
    Check,
    CheckCircle,
    PanelLeft,
    MessageSquare,
    Undo,
    StickyNote,
    ArrowLeft,
    ArrowRight,
    ArrowUpRight,
    Eye,
    EyeOff,
    Link,
    Columns,
    Contrast,
    Refresh,
    Layers,
    Edit,
    Crop,
    LayoutGrid,
    RotateCcw,
    Save,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronDown,
    ZoomIn,
    ZoomOut,
    Maximize,
    Command,
    Loader,
    Pin,
    GitBranch,
    #[allow(dead_code)]
    Sliders,
}

#[inline]
fn pt(r: Rect, x: f32, y: f32) -> Pos2 {
    pos2(r.left() + r.width() * x, r.top() + r.height() * y)
}

#[inline]
fn line(painter: &Painter, r: Rect, x0: f32, y0: f32, x1: f32, y1: f32, stroke: Stroke) {
    painter.line_segment([pt(r, x0, y0), pt(r, x1, y1)], stroke);
}

#[inline]
fn poly(painter: &Painter, r: Rect, pts: &[(f32, f32)], closed: bool, stroke: Stroke) {
    let mapped: Vec<Pos2> = pts.iter().map(|&(x, y)| pt(r, x, y)).collect();
    if closed {
        painter.add(Shape::closed_line(mapped, stroke));
    } else {
        painter.add(Shape::line(mapped, stroke));
    }
}

/// Paint a crisp vector stroke icon inside `rect` using `color`.
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height()).max(8.0);
    let r = Rect::from_center_size(rect.center(), vec2(side, side));
    let sw = (side * 0.115).clamp(1.2, 2.0);
    let stroke = Stroke::new(sw, color);
    let thin = Stroke::new((sw * 0.85).max(1.0), color);

    match icon {
        Icon::BookOpen => {
            // Left and right open book pages
            poly(
                painter,
                r,
                &[(0.10, 0.22), (0.38, 0.22), (0.50, 0.30), (0.50, 0.82), (0.38, 0.76), (0.10, 0.76)],
                true,
                stroke,
            );
            poly(
                painter,
                r,
                &[(0.90, 0.22), (0.62, 0.22), (0.50, 0.30), (0.50, 0.82), (0.62, 0.76), (0.90, 0.76)],
                true,
                stroke,
            );
        }
        Icon::Library => {
            // Three books standing + one leaning
            line(painter, r, 0.16, 0.18, 0.16, 0.84, stroke);
            line(painter, r, 0.36, 0.18, 0.36, 0.84, stroke);
            line(painter, r, 0.54, 0.24, 0.54, 0.84, stroke);
            line(painter, r, 0.70, 0.22, 0.86, 0.84, stroke);
        }
        Icon::Network => {
            let rad = side * 0.11;
            let top = pt(r, 0.50, 0.22);
            let bl = pt(r, 0.22, 0.76);
            let br = pt(r, 0.78, 0.76);
            painter.line_segment([top, bl], thin);
            painter.line_segment([top, br], thin);
            painter.line_segment([bl, br], thin);
            painter.circle_filled(top, rad, color);
            painter.circle_filled(bl, rad, color);
            painter.circle_filled(br, rad, color);
        }
        Icon::Highlighter => {
            // Angled chisel marker + baseline stroke
            poly(
                painter,
                r,
                &[(0.22, 0.68), (0.64, 0.18), (0.82, 0.34), (0.40, 0.82), (0.20, 0.84)],
                true,
                stroke,
            );
            line(painter, r, 0.14, 0.88, 0.86, 0.88, thin);
        }
        Icon::FileText => {
            poly(
                painter,
                r,
                &[(0.22, 0.12), (0.60, 0.12), (0.80, 0.32), (0.80, 0.88), (0.22, 0.88)],
                true,
                stroke,
            );
            poly(painter, r, &[(0.58, 0.12), (0.58, 0.34), (0.80, 0.34)], false, thin);
            line(painter, r, 0.34, 0.52, 0.68, 0.52, thin);
            line(painter, r, 0.34, 0.68, 0.64, 0.68, thin);
        }
        Icon::Paperclip => {
            poly(
                painter,
                r,
                &[
                    (0.76, 0.42),
                    (0.42, 0.76),
                    (0.26, 0.76),
                    (0.22, 0.60),
                    (0.58, 0.24),
                    (0.72, 0.24),
                    (0.76, 0.36),
                    (0.46, 0.66),
                    (0.38, 0.64),
                    (0.60, 0.42),
                ],
                false,
                stroke,
            );
        }
        Icon::Plus => {
            line(painter, r, 0.50, 0.20, 0.50, 0.80, stroke);
            line(painter, r, 0.20, 0.50, 0.80, 0.50, stroke);
        }
        Icon::Close => {
            line(painter, r, 0.24, 0.24, 0.76, 0.76, stroke);
            line(painter, r, 0.76, 0.24, 0.24, 0.76, stroke);
        }
        Icon::Search => {
            painter.circle_stroke(pt(r, 0.44, 0.44), side * 0.26, stroke);
            line(painter, r, 0.64, 0.64, 0.86, 0.86, stroke);
        }
        Icon::Sun => {
            painter.circle_stroke(pt(r, 0.50, 0.50), side * 0.18, stroke);
            for i in 0..8 {
                let a = (i as f32) * PI / 4.0;
                let (s, c) = a.sin_cos();
                line(
                    painter,
                    r,
                    0.50 + c * 0.30,
                    0.50 + s * 0.30,
                    0.50 + c * 0.42,
                    0.50 + s * 0.42,
                    thin,
                );
            }
        }
        Icon::Moon => {
            // Crisp crescent / half moon computed via exact circle-circle intersection
            // so the outer and inner arcs meet cleanly at both tips with zero overlap.
            let (c1x, c1y, r1) = (0.49_f32, 0.51_f32, 0.36_f32);
            let (c2x, c2y, r2) = (0.66_f32, 0.36_f32, 0.28_f32);
            let dx = c2x - c1x;
            let dy = c2y - c1y;
            let d = dx.hypot(dy);
            let a = (r1 * r1 - r2 * r2 + d * d) / (2.0 * d);
            let h = (r1 * r1 - a * a).max(0.0).sqrt();
            let mx = c1x + a * dx / d;
            let my = c1y + a * dy / d;
            let (ix1, iy1) = (mx + h * (-dy / d), my + h * (dx / d));
            let (ix2, iy2) = (mx - h * (-dy / d), my - h * (dx / d));

            // Outer arc sweeping clockwise (bottom -> left -> top) from ix1 to ix2
            let s1 = (iy1 - c1y).atan2(ix1 - c1x);
            let mut e1 = (iy2 - c1y).atan2(ix2 - c1x);
            if e1 <= s1 {
                e1 += 2.0 * PI;
            }
            let mut combined: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let ang = s1 + (i as f32 / 20.0) * (e1 - s1);
                    pt(r, c1x + r1 * ang.cos(), c1y + r1 * ang.sin())
                })
                .collect();

            // Inner concave arc sweeping smoothly back from ix2 to ix1
            let mut s2 = (iy2 - c2y).atan2(ix2 - c2x);
            let mut e2 = (iy1 - c2y).atan2(ix1 - c2x);
            if s2 < 0.0 {
                s2 += 2.0 * PI;
            }
            if e2 < 0.0 {
                e2 += 2.0 * PI;
            }
            if e2 > s2 {
                e2 -= 2.0 * PI;
            }
            for i in 1..14 {
                let ang = s2 + (i as f32 / 14.0) * (e2 - s2);
                combined.push(pt(r, c2x + r2 * ang.cos(), c2y + r2 * ang.sin()));
            }
            painter.add(Shape::closed_line(combined, stroke));
        }
        Icon::Upload => {
            line(painter, r, 0.50, 0.66, 0.50, 0.18, stroke);
            poly(painter, r, &[(0.30, 0.38), (0.50, 0.18), (0.70, 0.38)], false, stroke);
            poly(
                painter,
                r,
                &[(0.16, 0.66), (0.16, 0.84), (0.84, 0.84), (0.84, 0.66)],
                false,
                stroke,
            );
        }
        Icon::FileUp => {
            poly(
                painter,
                r,
                &[(0.22, 0.12), (0.60, 0.12), (0.80, 0.32), (0.80, 0.88), (0.22, 0.88)],
                true,
                stroke,
            );
            line(painter, r, 0.50, 0.74, 0.50, 0.42, stroke);
            poly(painter, r, &[(0.36, 0.56), (0.50, 0.42), (0.64, 0.56)], false, stroke);
        }
        Icon::Star | Icon::StarFilled => {
            let mut pts = Vec::with_capacity(10);
            for i in 0..10 {
                let angle = -PI / 2.0 + (i as f32) * PI / 5.0;
                let rad = if i % 2 == 0 { 0.40 } else { 0.18 };
                pts.push(pt(r, 0.50 + rad * angle.cos(), 0.52 + rad * angle.sin()));
            }
            if icon == Icon::StarFilled {
                // Draw crisp filled star using 5 triangles from center
                let center = pt(r, 0.50, 0.52);
                for i in 0..10 {
                    let a = pts[i];
                    let b = pts[(i + 1) % 10];
                    painter.add(Shape::convex_polygon(vec![center, a, b], color, Stroke::NONE));
                }
            }
            painter.add(Shape::closed_line(pts, thin));
        }
        Icon::AlertCircle => {
            painter.circle_stroke(pt(r, 0.50, 0.50), side * 0.38, stroke);
            line(painter, r, 0.50, 0.30, 0.50, 0.54, stroke);
            painter.circle_filled(pt(r, 0.50, 0.69), (sw * 0.72).max(1.0), color);
        }
        Icon::AlertTriangle => {
            poly(painter, r, &[(0.50, 0.14), (0.88, 0.84), (0.12, 0.84)], true, stroke);
            line(painter, r, 0.50, 0.38, 0.50, 0.58, stroke);
            painter.circle_filled(pt(r, 0.50, 0.71), (sw * 0.68).max(1.0), color);
        }
        Icon::Download => {
            line(painter, r, 0.50, 0.18, 0.50, 0.66, stroke);
            poly(painter, r, &[(0.30, 0.48), (0.50, 0.68), (0.70, 0.48)], false, stroke);
            poly(
                painter,
                r,
                &[(0.16, 0.68), (0.16, 0.84), (0.84, 0.84), (0.84, 0.68)],
                false,
                stroke,
            );
        }
        Icon::Folder => {
            poly(
                painter,
                r,
                &[
                    (0.12, 0.24),
                    (0.42, 0.24),
                    (0.50, 0.34),
                    (0.88, 0.34),
                    (0.88, 0.82),
                    (0.12, 0.82),
                ],
                true,
                stroke,
            );
        }
        Icon::FolderPlus => {
            poly(
                painter,
                r,
                &[
                    (0.12, 0.24),
                    (0.42, 0.24),
                    (0.50, 0.34),
                    (0.88, 0.34),
                    (0.88, 0.82),
                    (0.12, 0.82),
                ],
                true,
                stroke,
            );
            line(painter, r, 0.50, 0.46, 0.50, 0.70, thin);
            line(painter, r, 0.38, 0.58, 0.62, 0.58, thin);
        }
        Icon::FolderOpen => {
            poly(
                painter,
                r,
                &[(0.12, 0.24), (0.40, 0.24), (0.48, 0.34), (0.82, 0.34), (0.82, 0.48)],
                false,
                stroke,
            );
            poly(
                painter,
                r,
                &[(0.12, 0.24), (0.12, 0.80), (0.24, 0.48), (0.90, 0.48), (0.78, 0.80), (0.12, 0.80)],
                false,
                stroke,
            );
        }
        Icon::Sparkles => {
            // 4-point star + small accent sparkle
            poly(
                painter,
                r,
                &[
                    (0.44, 0.14),
                    (0.52, 0.40),
                    (0.78, 0.48),
                    (0.52, 0.56),
                    (0.44, 0.82),
                    (0.36, 0.56),
                    (0.10, 0.48),
                    (0.36, 0.40),
                ],
                true,
                thin,
            );
            line(painter, r, 0.78, 0.14, 0.78, 0.30, thin);
            line(painter, r, 0.70, 0.22, 0.86, 0.22, thin);
        }
        Icon::Tag => {
            poly(
                painter,
                r,
                &[(0.16, 0.16), (0.50, 0.16), (0.86, 0.52), (0.52, 0.86), (0.16, 0.50)],
                true,
                stroke,
            );
            painter.circle_filled(pt(r, 0.34, 0.34), (sw * 0.75).max(1.0), color);
        }
        Icon::ShieldAlert => {
            poly(
                painter,
                r,
                &[(0.50, 0.12), (0.84, 0.24), (0.80, 0.58), (0.50, 0.88), (0.20, 0.58), (0.16, 0.24)],
                true,
                stroke,
            );
            line(painter, r, 0.50, 0.32, 0.50, 0.54, stroke);
            painter.circle_filled(pt(r, 0.50, 0.67), (sw * 0.68).max(1.0), color);
        }
        Icon::GitMerge => {
            painter.circle_stroke(pt(r, 0.28, 0.24), side * 0.10, stroke);
            painter.circle_stroke(pt(r, 0.28, 0.78), side * 0.10, stroke);
            painter.circle_stroke(pt(r, 0.74, 0.74), side * 0.10, stroke);
            line(painter, r, 0.28, 0.34, 0.28, 0.68, stroke);
            poly(painter, r, &[(0.28, 0.36), (0.42, 0.60), (0.64, 0.72)], false, stroke);
        }
        Icon::GitBranch => {
            painter.circle_stroke(pt(r, 0.28, 0.24), side * 0.10, stroke);
            painter.circle_stroke(pt(r, 0.28, 0.78), side * 0.10, stroke);
            painter.circle_stroke(pt(r, 0.74, 0.28), side * 0.10, stroke);
            line(painter, r, 0.28, 0.34, 0.28, 0.68, stroke);
            poly(painter, r, &[(0.74, 0.38), (0.66, 0.60), (0.38, 0.74)], false, stroke);
        }
        Icon::Settings => {
            painter.circle_stroke(pt(r, 0.50, 0.50), side * 0.15, stroke);
            painter.circle_stroke(pt(r, 0.50, 0.50), side * 0.29, thin);
            for i in 0..8 {
                let a = (i as f32) * PI / 4.0;
                let (s, c) = a.sin_cos();
                line(
                    painter,
                    r,
                    0.50 + c * 0.29,
                    0.50 + s * 0.29,
                    0.50 + c * 0.42,
                    0.50 + s * 0.42,
                    stroke,
                );
            }
        }
        Icon::Globe => {
            painter.circle_stroke(pt(r, 0.50, 0.50), side * 0.38, stroke);
            line(painter, r, 0.12, 0.50, 0.88, 0.50, thin);
            line(painter, r, 0.50, 0.12, 0.50, 0.88, thin);
            poly(
                painter,
                r,
                &[(0.50, 0.12), (0.68, 0.32), (0.68, 0.68), (0.50, 0.88), (0.32, 0.68), (0.32, 0.32)],
                true,
                thin,
            );
        }
        Icon::ExternalLink => {
            poly(
                painter,
                r,
                &[(0.52, 0.22), (0.18, 0.22), (0.18, 0.82), (0.78, 0.82), (0.78, 0.48)],
                false,
                stroke,
            );
            poly(painter, r, &[(0.58, 0.16), (0.84, 0.16), (0.84, 0.42)], false, stroke);
            line(painter, r, 0.46, 0.54, 0.84, 0.16, stroke);
        }
        Icon::Trash => {
            line(painter, r, 0.16, 0.26, 0.84, 0.26, stroke);
            poly(painter, r, &[(0.38, 0.26), (0.38, 0.16), (0.62, 0.16), (0.62, 0.26)], false, thin);
            poly(painter, r, &[(0.24, 0.26), (0.28, 0.84), (0.72, 0.84), (0.76, 0.26)], false, stroke);
            line(painter, r, 0.42, 0.40, 0.42, 0.72, thin);
            line(painter, r, 0.58, 0.40, 0.58, 0.72, thin);
        }
        Icon::Copy => {
            painter.rect_stroke(
                Rect::from_min_max(pt(r, 0.36, 0.34), pt(r, 0.84, 0.84)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            poly(
                painter,
                r,
                &[(0.32, 0.66), (0.18, 0.66), (0.18, 0.18), (0.66, 0.18), (0.66, 0.30)],
                false,
                thin,
            );
        }
        Icon::Check => {
            poly(painter, r, &[(0.20, 0.52), (0.42, 0.74), (0.82, 0.28)], false, stroke);
        }
        Icon::CheckCircle => {
            painter.circle_stroke(pt(r, 0.50, 0.50), side * 0.38, stroke);
            poly(painter, r, &[(0.32, 0.52), (0.45, 0.66), (0.70, 0.36)], false, stroke);
        }
        Icon::PanelLeft => {
            painter.rect_stroke(
                Rect::from_min_max(pt(r, 0.14, 0.18), pt(r, 0.86, 0.82)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            line(painter, r, 0.38, 0.18, 0.38, 0.82, stroke);
        }
        Icon::MessageSquare => {
            poly(
                painter,
                r,
                &[(0.16, 0.20), (0.84, 0.20), (0.84, 0.68), (0.42, 0.68), (0.20, 0.86), (0.20, 0.68), (0.16, 0.68)],
                true,
                stroke,
            );
            line(painter, r, 0.50, 0.34, 0.50, 0.54, thin);
            line(painter, r, 0.40, 0.44, 0.60, 0.44, thin);
        }
        Icon::Undo => {
            poly(painter, r, &[(0.34, 0.20), (0.16, 0.38), (0.34, 0.56)], false, stroke);
            poly(
                painter,
                r,
                &[(0.18, 0.38), (0.64, 0.38), (0.80, 0.48), (0.82, 0.64), (0.70, 0.78), (0.34, 0.78)],
                false,
                stroke,
            );
        }
        Icon::StickyNote => {
            poly(
                painter,
                r,
                &[(0.18, 0.16), (0.82, 0.16), (0.82, 0.64), (0.62, 0.84), (0.18, 0.84)],
                true,
                stroke,
            );
            poly(painter, r, &[(0.62, 0.84), (0.62, 0.64), (0.82, 0.64)], false, thin);
        }
        Icon::ArrowLeft => {
            line(painter, r, 0.80, 0.50, 0.22, 0.50, stroke);
            poly(painter, r, &[(0.44, 0.28), (0.22, 0.50), (0.44, 0.72)], false, stroke);
        }
        Icon::ArrowRight => {
            line(painter, r, 0.20, 0.50, 0.78, 0.50, stroke);
            poly(painter, r, &[(0.56, 0.28), (0.78, 0.50), (0.56, 0.72)], false, stroke);
        }
        Icon::ArrowUpRight => {
            line(painter, r, 0.26, 0.74, 0.76, 0.24, stroke);
            poly(painter, r, &[(0.40, 0.24), (0.76, 0.24), (0.76, 0.60)], false, stroke);
        }
        Icon::Eye => {
            poly(
                painter,
                r,
                &[(0.10, 0.50), (0.28, 0.28), (0.50, 0.22), (0.72, 0.28), (0.90, 0.50), (0.72, 0.72), (0.50, 0.78), (0.28, 0.72)],
                true,
                stroke,
            );
            painter.circle_stroke(pt(r, 0.50, 0.50), side * 0.13, stroke);
        }
        Icon::EyeOff => {
            poly(
                painter,
                r,
                &[(0.12, 0.50), (0.30, 0.30), (0.50, 0.24), (0.72, 0.30), (0.88, 0.50)],
                false,
                thin,
            );
            poly(
                painter,
                r,
                &[(0.12, 0.50), (0.30, 0.70), (0.50, 0.76), (0.72, 0.70), (0.88, 0.50)],
                false,
                thin,
            );
            line(painter, r, 0.18, 0.18, 0.82, 0.82, stroke);
        }
        Icon::Link => {
            poly(
                painter,
                r,
                &[(0.44, 0.34), (0.56, 0.22), (0.72, 0.22), (0.78, 0.34), (0.64, 0.48)],
                false,
                stroke,
            );
            poly(
                painter,
                r,
                &[(0.56, 0.66), (0.44, 0.78), (0.28, 0.78), (0.22, 0.66), (0.36, 0.52)],
                false,
                stroke,
            );
            line(painter, r, 0.38, 0.62, 0.62, 0.38, stroke);
        }
        Icon::Columns => {
            painter.rect_stroke(
                Rect::from_min_max(pt(r, 0.14, 0.18), pt(r, 0.86, 0.82)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            line(painter, r, 0.50, 0.18, 0.50, 0.82, stroke);
        }
        Icon::Contrast => {
            painter.circle_stroke(pt(r, 0.50, 0.50), side * 0.36, stroke);
            // Filled right half-circle approximation
            let mut half = Vec::with_capacity(10);
            for i in 0..=8 {
                let a = -PI / 2.0 + (i as f32 / 8.0) * PI;
                half.push(pt(r, 0.50 + 0.35 * a.cos(), 0.50 + 0.35 * a.sin()));
            }
            painter.add(Shape::convex_polygon(half, color, Stroke::NONE));
        }
        Icon::Refresh => {
            let pts: Vec<Pos2> = (0..=14)
                .map(|i| {
                    let a = -0.25 * PI + (i as f32 / 14.0) * 1.55 * PI;
                    pt(r, 0.50 + 0.32 * a.cos(), 0.50 + 0.32 * a.sin())
                })
                .collect();
            painter.add(Shape::line(pts, stroke));
            poly(painter, r, &[(0.66, 0.16), (0.82, 0.24), (0.76, 0.42)], false, stroke);
        }
        Icon::Layers => {
            poly(painter, r, &[(0.50, 0.16), (0.86, 0.34), (0.50, 0.52), (0.14, 0.34)], true, stroke);
            poly(painter, r, &[(0.14, 0.52), (0.50, 0.70), (0.86, 0.52)], false, thin);
            poly(painter, r, &[(0.14, 0.68), (0.50, 0.86), (0.86, 0.68)], false, thin);
        }
        Icon::Edit => {
            poly(
                painter,
                r,
                &[(0.18, 0.82), (0.24, 0.60), (0.68, 0.16), (0.84, 0.32), (0.40, 0.76)],
                true,
                stroke,
            );
            line(painter, r, 0.58, 0.26, 0.74, 0.42, thin);
        }
        Icon::Crop => {
            poly(painter, r, &[(0.30, 0.14), (0.30, 0.70), (0.86, 0.70)], false, stroke);
            poly(painter, r, &[(0.14, 0.30), (0.70, 0.30), (0.70, 0.86)], false, stroke);
        }
        Icon::LayoutGrid => {
            let rects = [
                (0.14, 0.14, 0.44, 0.44),
                (0.56, 0.14, 0.86, 0.44),
                (0.14, 0.56, 0.44, 0.86),
                (0.56, 0.56, 0.86, 0.86),
            ];
            for (x0, y0, x1, y1) in rects {
                painter.rect_stroke(
                    Rect::from_min_max(pt(r, x0, y0), pt(r, x1, y1)),
                    CornerRadius::same(1),
                    thin,
                    egui::StrokeKind::Inside,
                );
            }
        }
        Icon::RotateCcw => {
            let pts: Vec<Pos2> = (0..=14)
                .map(|i| {
                    let a = 1.25 * PI - (i as f32 / 14.0) * 1.55 * PI;
                    pt(r, 0.50 + 0.32 * a.cos(), 0.50 + 0.32 * a.sin())
                })
                .collect();
            painter.add(Shape::line(pts, stroke));
            poly(painter, r, &[(0.34, 0.16), (0.18, 0.24), (0.24, 0.42)], false, stroke);
        }
        Icon::Save => {
            poly(
                painter,
                r,
                &[(0.18, 0.16), (0.70, 0.16), (0.84, 0.30), (0.84, 0.84), (0.18, 0.84)],
                true,
                stroke,
            );
            painter.rect_stroke(
                Rect::from_min_max(pt(r, 0.30, 0.16), pt(r, 0.64, 0.38)),
                CornerRadius::ZERO,
                thin,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                Rect::from_min_max(pt(r, 0.28, 0.54), pt(r, 0.72, 0.84)),
                CornerRadius::ZERO,
                thin,
                egui::StrokeKind::Inside,
            );
        }
        Icon::ChevronLeft => {
            poly(painter, r, &[(0.62, 0.22), (0.34, 0.50), (0.62, 0.78)], false, stroke);
        }
        Icon::ChevronRight => {
            poly(painter, r, &[(0.38, 0.22), (0.66, 0.50), (0.38, 0.78)], false, stroke);
        }
        Icon::ChevronUp => {
            poly(painter, r, &[(0.22, 0.62), (0.50, 0.34), (0.78, 0.62)], false, stroke);
        }
        Icon::ChevronDown => {
            poly(painter, r, &[(0.22, 0.38), (0.50, 0.66), (0.78, 0.38)], false, stroke);
        }
        Icon::ZoomIn => {
            painter.circle_stroke(pt(r, 0.44, 0.44), side * 0.26, stroke);
            line(painter, r, 0.64, 0.64, 0.86, 0.86, stroke);
            line(painter, r, 0.44, 0.32, 0.44, 0.56, thin);
            line(painter, r, 0.32, 0.44, 0.56, 0.44, thin);
        }
        Icon::ZoomOut => {
            painter.circle_stroke(pt(r, 0.44, 0.44), side * 0.26, stroke);
            line(painter, r, 0.64, 0.64, 0.86, 0.86, stroke);
            line(painter, r, 0.32, 0.44, 0.56, 0.44, thin);
        }
        Icon::Maximize => {
            poly(painter, r, &[(0.18, 0.38), (0.18, 0.18), (0.38, 0.18)], false, stroke);
            poly(painter, r, &[(0.62, 0.18), (0.82, 0.18), (0.82, 0.38)], false, stroke);
            poly(painter, r, &[(0.82, 0.62), (0.82, 0.82), (0.62, 0.82)], false, stroke);
            poly(painter, r, &[(0.38, 0.82), (0.18, 0.82), (0.18, 0.62)], false, stroke);
        }
        Icon::Command => {
            let rad = side * 0.12;
            painter.circle_stroke(pt(r, 0.28, 0.28), rad, thin);
            painter.circle_stroke(pt(r, 0.72, 0.28), rad, thin);
            painter.circle_stroke(pt(r, 0.28, 0.72), rad, thin);
            painter.circle_stroke(pt(r, 0.72, 0.72), rad, thin);
            painter.rect_stroke(
                Rect::from_min_max(pt(r, 0.38, 0.38), pt(r, 0.62, 0.62)),
                CornerRadius::ZERO,
                thin,
                egui::StrokeKind::Inside,
            );
        }
        Icon::Loader => {
            for i in 0..8 {
                let a = (i as f32) * PI / 4.0;
                let (s, c) = a.sin_cos();
                let alpha = ((i as f32 + 1.0) / 8.0 * 255.0) as u8;
                let col = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
                line(
                    painter,
                    r,
                    0.50 + c * 0.22,
                    0.50 + s * 0.22,
                    0.50 + c * 0.40,
                    0.50 + s * 0.40,
                    Stroke::new(sw, col),
                );
            }
        }
        Icon::Pin => {
            line(painter, r, 0.50, 0.58, 0.50, 0.88, stroke);
            poly(
                painter,
                r,
                &[(0.28, 0.20), (0.72, 0.20), (0.64, 0.44), (0.78, 0.58), (0.22, 0.58), (0.36, 0.44)],
                true,
                stroke,
            );
        }
        Icon::Sliders => {
            line(painter, r, 0.16, 0.28, 0.84, 0.28, thin);
            line(painter, r, 0.16, 0.50, 0.84, 0.50, thin);
            line(painter, r, 0.16, 0.72, 0.84, 0.72, thin);
            painter.circle_filled(pt(r, 0.34, 0.28), side * 0.09, color);
            painter.circle_filled(pt(r, 0.66, 0.50), side * 0.09, color);
            painter.circle_filled(pt(r, 0.42, 0.72), side * 0.09, color);
        }
    }
}

/// Paint the IterLit indigo-to-teal brand badge (`24x24` rounded square + Iterated Page pictogram).
pub fn paint_brand_mark(painter: &Painter, rect: Rect) {
    let side = rect.width().min(rect.height()).max(8.0);
    let r = Rect::from_center_size(rect.center(), vec2(side, side));
    let radius = CornerRadius::same((side * 0.23).round().clamp(3.0, 12.0) as u8);
    painter.rect_filled(r, radius, Color32::from_rgb(0x4f, 0x46, 0xe5));
    // Subtle teal bottom-right diagonal tint simulating linear-gradient(135deg, #4f46e5, #0d9488)
    let lower = Rect::from_min_max(
        pos2(r.left() + r.width() * 0.32, r.top() + r.height() * 0.32),
        r.max,
    );
    painter.rect_filled(
        lower,
        radius,
        Color32::from_rgba_unmultiplied(0x0d, 0x94, 0x88, 185),
    );

    // Twin orbiting circular iteration arrows
    let arc_sw = (side * 0.082).clamp(1.3, 3.2);
    let arc_stroke = Stroke::new(arc_sw, Color32::WHITE);
    let arc_r = 0.37_f32;
    let draw_orbit_arc = |start_deg: f32, end_deg: f32| {
        let pts: Vec<Pos2> = (0..=14)
            .map(|i| {
                let deg = start_deg + (i as f32 / 14.0) * (end_deg - start_deg);
                let a = deg.to_radians();
                pt(r, 0.50 + arc_r * a.cos(), 0.50 + arc_r * a.sin())
            })
            .collect();
        painter.add(Shape::line(pts, arc_stroke));
        // Small crisp arrowhead aligned with end of clockwise arc
        let tip_a = (end_deg + 20.0).to_radians();
        let base_a = (end_deg - 4.0).to_radians();
        let (bx, by) = (0.50 + arc_r * base_a.cos(), 0.50 + arc_r * base_a.sin());
        let (rx, ry) = (base_a.cos(), base_a.sin());
        let w = 0.095_f32;
        let tip = pt(r, 0.50 + arc_r * tip_a.cos(), 0.50 + arc_r * tip_a.sin());
        let po = pt(r, bx + rx * w, by + ry * w);
        let pi = pt(r, bx - rx * w, by - ry * w);
        painter.add(Shape::convex_polygon(vec![tip, po, pi], Color32::WHITE, Stroke::NONE));
    };
    draw_orbit_arc(196.0, 316.0);
    draw_orbit_arc(16.0, 136.0);

    // Solid white folded-corner document page in center
    let page_poly = vec![
        pt(r, 0.36, 0.31),
        pt(r, 0.56, 0.31),
        pt(r, 0.65, 0.40),
        pt(r, 0.65, 0.69),
        pt(r, 0.36, 0.69),
    ];
    painter.add(Shape::convex_polygon(page_poly, Color32::WHITE, Stroke::NONE));
    // Dog-ear fold accent
    painter.add(Shape::convex_polygon(
        vec![pt(r, 0.56, 0.31), pt(r, 0.56, 0.40), pt(r, 0.65, 0.40)],
        Color32::from_rgb(0x4a, 0x86, 0xe8),
        Stroke::NONE,
    ));
    // Two clean content lines on the page
    let bar_sw = (side * 0.055).clamp(1.0, 2.5);
    line(
        painter,
        r,
        0.41,
        0.50,
        0.59,
        0.50,
        Stroke::new(bar_sw, Color32::from_rgb(0x2c, 0x60, 0xda)),
    );
    line(
        painter,
        r,
        0.41,
        0.60,
        0.54,
        0.60,
        Stroke::new(bar_sw, Color32::from_rgb(0x10, 0x8c, 0x90)),
    );
}

/// Allocate space and draw an inline vector icon.
pub fn draw_icon(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_icon(ui.painter(), rect, icon, color);
    }
    resp
}

/// Crisp toolbar button with leading vector icon + label matching LitReader's `.icon-btn`.
#[allow(dead_code)]
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, active: bool) -> Response {
    let dark = ui.visuals().dark_mode;
    let pal = theme::palette(dark);
    let fill = if active {
        pal.accent_soft(dark)
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active {
        pal.accent
    } else {
        pal.text_secondary
    };
    let border = if active {
        Stroke::new(1.0, pal.accent)
    } else {
        Stroke::new(1.0, Color32::TRANSPARENT)
    };
    icon_button_styled(ui, icon, label, 28.0, 13.5, fill, fg, border, true)
}

/// Crisp outlined secondary button with leading vector icon + label.
pub fn outlined_icon_button(ui: &mut Ui, icon: Icon, label: &str, active: bool) -> Response {
    let dark = ui.visuals().dark_mode;
    let pal = theme::palette(dark);
    let fill = if active {
        pal.accent_soft(dark)
    } else {
        pal.bg_surface
    };
    let fg = if active {
        pal.accent
    } else {
        pal.text_primary
    };
    let border = Stroke::new(1.0, if active { pal.accent } else { pal.border_strong });
    icon_button_styled(ui, icon, label, 28.0, 13.0, fill, fg, border, false)
}

/// Filled colored button with leading vector icon + label (e.g., Primary Accent or Danger).
pub fn icon_button_colored(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    fill: Color32,
    text_color: Color32,
    stroke: Stroke,
) -> Response {
    icon_button_styled(ui, icon, label, 28.0, 13.0, fill, text_color, stroke, false)
}

/// Core icon+label button renderer with crisp hover transition and consistent padding.
pub fn icon_button_styled(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    height: f32,
    icon_size: f32,
    fill: Color32,
    fg: Color32,
    stroke: Stroke,
    subtle_hover: bool,
) -> Response {
    let font_id = FontId::proportional(12.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font_id, fg);
    let pad_x = 8.0;
    let gap = if label.is_empty() { 0.0 } else { 5.0 };
    let width = (pad_x * 2.0 + icon_size + gap + galley.size().x).ceil();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());

    if ui.is_rect_visible(rect) {
        let dark = ui.visuals().dark_mode;
        let pal = theme::palette(dark);
        let hovered = resp.hovered() && ui.is_enabled();
        let draw_fill = if !ui.is_enabled() {
            fill.gamma_multiply(0.55)
        } else if hovered {
            if subtle_hover && fill == Color32::TRANSPARENT {
                if dark {
                    Color32::from_rgb(0x1e, 0x29, 0x3b)
                } else {
                    Color32::from_rgb(0xf1, 0xf5, 0xf9)
                }
            } else if fill == pal.bg_surface || fill == Color32::TRANSPARENT {
                ui.visuals().widgets.hovered.bg_fill
            } else {
                fill.gamma_multiply(0.92)
            }
        } else {
            fill
        };
        let draw_stroke = if hovered && stroke.width == 0.0 && subtle_hover {
            Stroke::new(1.0, pal.border)
        } else {
            stroke
        };
        let draw_fg = if !ui.is_enabled() {
            fg.gamma_multiply(0.5)
        } else if hovered && subtle_hover && fg == pal.text_secondary {
            pal.text_primary
        } else {
            fg
        };

        ui.painter()
            .rect(rect, CornerRadius::same(6), draw_fill, draw_stroke, egui::StrokeKind::Inside);

        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_size * 0.5, rect.center().y),
            vec2(icon_size, icon_size),
        );
        paint_icon(ui.painter(), icon_rect, icon, draw_fg);

        if !label.is_empty() {
            let text_pos = pos2(
                icon_rect.right() + gap,
                rect.center().y - galley.size().y * 0.5,
            );
            let final_galley = if draw_fg == fg {
                galley
            } else {
                ui.painter()
                    .layout_no_wrap(label.to_string(), FontId::proportional(12.0), draw_fg)
            };
            ui.painter().galley(text_pos, final_galley, draw_fg);
        }
    }

    resp
}

/// Square / compact icon-only button (e.g., Close X, Theme Sun/Moon, Trash, Chevrons, Zoom).
pub fn icon_only_button(
    ui: &mut Ui,
    icon: Icon,
    size: Vec2,
    active: bool,
    tooltip: &str,
) -> Response {
    let dark = ui.visuals().dark_mode;
    let pal = theme::palette(dark);
    let fill = if active {
        pal.accent_soft(dark)
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active {
        pal.accent
    } else {
        pal.text_secondary
    };
    let stroke = if active {
        Stroke::new(1.0, pal.accent)
    } else {
        Stroke::NONE
    };
    icon_only_colored(ui, icon, size, fg, fill, stroke, tooltip)
}

/// Square / compact icon-only button with explicit fill, icon color, and border stroke.
pub fn icon_only_colored(
    ui: &mut Ui,
    icon: Icon,
    size: Vec2,
    icon_color: Color32,
    fill: Color32,
    stroke: Stroke,
    tooltip: &str,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let dark = ui.visuals().dark_mode;
        let pal = theme::palette(dark);
        let hovered = resp.hovered() && ui.is_enabled();
        let draw_fill = if !ui.is_enabled() {
            fill.gamma_multiply(0.5)
        } else if hovered {
            if fill == Color32::TRANSPARENT {
                if dark {
                    Color32::from_rgb(0x1e, 0x29, 0x3b)
                } else {
                    Color32::from_rgb(0xe2, 0xe8, 0xf0)
                }
            } else {
                ui.visuals().widgets.hovered.bg_fill
            }
        } else {
            fill
        };
        let draw_fg = if !ui.is_enabled() {
            icon_color.gamma_multiply(0.45)
        } else if hovered && icon_color == pal.text_secondary {
            pal.text_primary
        } else {
            icon_color
        };
        ui.painter()
            .rect(rect, CornerRadius::same(6), draw_fill, stroke, egui::StrokeKind::Inside);
        let icon_side = (size.x.min(size.y) * 0.56).clamp(10.0, 16.0);
        paint_icon(
            ui.painter(),
            Rect::from_center_size(rect.center(), vec2(icon_side, icon_side)),
            icon,
            draw_fg,
        );
    }
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Compact red-hover close (`X`) button matching `.close-x-btn`.
pub fn close_x_button(ui: &mut Ui, size: f32, tooltip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    if ui.is_rect_visible(rect) {
        let dark = ui.visuals().dark_mode;
        let pal = theme::palette(dark);
        let hovered = resp.hovered();
        let fill = if hovered {
            Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 32)
        } else {
            Color32::TRANSPARENT
        };
        let fg = if hovered { pal.danger } else { pal.text_muted };
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), fill);
        let icon_side = (size * 0.54).clamp(9.0, 14.0);
        paint_icon(
            ui.painter(),
            Rect::from_center_size(rect.center(), vec2(icon_side, icon_side)),
            Icon::Close,
            fg,
        );
    }
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Small keyboard-shortcut keycap badge (e.g. `Ctrl+K`).
pub fn keycap_badge(ui: &mut Ui, text: &str) {
    let dark = ui.visuals().dark_mode;
    let pal = theme::palette(dark);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(10.0), pal.text_muted);
    let size = vec2(galley.size().x + 8.0, 16.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect(
            rect,
            CornerRadius::same(4),
            pal.bg_subtle,
            Stroke::new(1.0, pal.border),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(10.0),
            pal.text_muted,
        );
    }
}
