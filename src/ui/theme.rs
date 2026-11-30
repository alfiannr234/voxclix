use std::f32::consts::TAU;

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, Sense,
    Shape, Stroke, StrokeKind, Vec2,
};

use crate::profile::parse_hex_rgb;

// Exact palette tokens from drafts/interface-draft.html
pub const BG_CHROME: Color32 = Color32::from_rgb(0x09, 0x0A, 0x0C);
pub const BG_CANVAS: Color32 = Color32::from_rgb(0x11, 0x12, 0x14);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(0x19, 0x1B, 0x1F);
pub const BG_SURFACE: Color32 = Color32::from_rgb(0x23, 0x25, 0x2B);
pub const BG_SURFACE_HOVER: Color32 = Color32::from_rgb(0x2C, 0x2F, 0x37);
pub const BG_INPUT: Color32 = Color32::from_rgb(0x06, 0x07, 0x09);

pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x24, 0x27, 0x2E);
pub const BORDER_CHIP: Color32 = Color32::from_rgb(0x3D, 0x41, 0x4C);
pub const BORDER_DISC: Color32 = Color32::from_rgb(0x2A, 0x2D, 0x36);
pub const BORDER_DISC_HOVER: Color32 = Color32::from_rgb(0x5B, 0x62, 0x73);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF4, 0xF6, 0xF8);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xA3, 0xAA, 0xB6);
pub const TEXT_CHIP: Color32 = Color32::from_rgb(0xD6, 0xDB, 0xE3);
pub const TEXT_ON_ACCENT: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);

// Studio-red brand tokens derived from assets/voxclix-icon.svg (#F24B3E -> #D42F24).
// ACCENT (#FA5B4F) passes WCAG AA (>= 4.5:1) on all dark surfaces;
// ACCENT_FILL (#D42F24) passes WCAG AA (4.96:1) with white TEXT_ON_ACCENT on filled CTAs.
pub const ACCENT: Color32 = Color32::from_rgb(0xFA, 0x5B, 0x4F);
pub const ACCENT_FILL: Color32 = Color32::from_rgb(0xD4, 0x2F, 0x24);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0xFF, 0x76, 0x6B);
pub const ACCENT_TINT: Color32 = Color32::from_rgba_premultiplied(34, 11, 9, 36);
pub const ACCENT_NAV_BG: Color32 = Color32::from_rgba_premultiplied(19, 6, 5, 20);
pub const ACCENT_HALO: Color32 = Color32::from_rgba_premultiplied(61, 19, 16, 64);

pub const DANGER: Color32 = Color32::from_rgb(0xFF, 0x7A, 0x7A);
pub const DANGER_BG: Color32 = Color32::from_rgb(0x2A, 0x17, 0x1A);
pub const FAVORITE_GOLD: Color32 = Color32::from_rgb(0xF5, 0xC5, 0x42);

#[derive(Clone, Copy, Debug)]
pub enum NavIcon {
    Soundboard,
    Voicelab,
    Settings,
    Guides,
}

/// Applies the exact dark visual system from `drafts/interface-draft.html`.
pub fn apply_draft_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_SIDEBAR;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_CHIP);
    visuals.window_corner_radius = CornerRadius::same(10);

    visuals.selection.bg_fill = Color32::from_rgb(0x5A, 0x1D, 0x1B);
    visuals.selection.stroke = Stroke::new(2.0_f32, ACCENT);

    let cr = CornerRadius::same(6);
    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.weak_bg_fill = BG_SIDEBAR;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = cr;

    visuals.widgets.inactive.bg_fill = BG_SURFACE;
    visuals.widgets.inactive.weak_bg_fill = BG_SURFACE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_CHIP);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = cr;

    visuals.widgets.hovered.bg_fill = BG_SURFACE_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_SURFACE_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.5_f32, TEXT_SECONDARY);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = cr;

    visuals.widgets.active.bg_fill = ACCENT_FILL;
    visuals.widgets.active.weak_bg_fill = ACCENT_FILL;
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5_f32, TEXT_ON_ACCENT);
    visuals.widgets.active.corner_radius = cr;

    visuals.widgets.open.bg_fill = BG_SURFACE_HOVER;
    visuals.widgets.open.weak_bg_fill = BG_SURFACE_HOVER;
    visuals.widgets.open.bg_stroke = Stroke::new(1.5_f32, ACCENT);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.open.corner_radius = cr;

    ctx.set_visuals(visuals);
}

/// Derives `(dark_tinted_disc_bg, vivid_foreground)` from a pad's accent hex.
pub fn pad_disc_colors(accent_hex: &str) -> (Color32, Color32) {
    let (r, g, b) = parse_hex_rgb(accent_hex).unwrap_or((0xF2, 0x4B, 0x3E));
    let fg = Color32::from_rgb(r, g, b);
    // Blend 16% of foreground tint over #181a20 for the deep circular disc background.
    let mix = |base: u8, tint: u8| -> u8 {
        ((base as f32) * 0.84 + (tint as f32) * 0.16).round() as u8
    };
    let bg = Color32::from_rgb(mix(0x16, r), mix(0x18, g), mix(0x1E, b));
    (bg, fg)
}

/// Draws the center titlebar geometric waveform emblem (`M2 8L6 3L10 13L15 2L20 13L24 5L28 8`).
pub fn paint_titlebar_waveform(painter: &Painter, rect: Rect, peak: f32, active: bool) {
    let scale_y = 0.65 + (peak.clamp(0.0, 1.0) * 0.65);
    let mid_y = rect.center().y;
    let pts_norm: [(f32, f32); 7] = [
        (0.0, 0.0),
        (0.15, -0.62),
        (0.31, 0.62),
        (0.50, -0.75),
        (0.69, 0.62),
        (0.85, -0.38),
        (1.0, 0.0),
    ];
    let pts: Vec<Pos2> = pts_norm
        .iter()
        .map(|&(nx, ny)| {
            pos2(
                rect.left() + nx * rect.width(),
                mid_y + ny * (rect.height() * 0.5) * scale_y,
            )
        })
        .collect();
    let color = if active || peak > 0.02 {
        ACCENT
    } else {
        TEXT_PRIMARY
    };
    painter.add(Shape::line(pts, Stroke::new(2.0_f32, color)));
}

/// Draws crisp vector navigation icons matching `drafts/interface-draft.html`.
pub fn paint_nav_icon(painter: &Painter, rect: Rect, icon: NavIcon, color: Color32) {
    let stroke = Stroke::new(1.6_f32, color);
    let w = rect.width();
    let h = rect.height();
    let p = |nx: f32, ny: f32| pos2(rect.left() + nx * w, rect.top() + ny * h);

    match icon {
        NavIcon::Soundboard => {
            for (x0, y0) in [(0.15, 0.15), (0.55, 0.15), (0.15, 0.55), (0.55, 0.55)] {
                let r = Rect::from_min_max(p(x0, y0), p(x0 + 0.30, y0 + 0.30));
                painter.rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Middle);
            }
        }
        NavIcon::Voicelab => {
            painter.line_segment([p(0.38, 0.15), p(0.62, 0.15)], stroke);
            let flask = vec![
                p(0.42, 0.15),
                p(0.42, 0.38),
                p(0.20, 0.78),
                p(0.25, 0.86),
                p(0.75, 0.86),
                p(0.80, 0.78),
                p(0.58, 0.38),
                p(0.58, 0.15),
            ];
            painter.add(Shape::line(flask, stroke));
            painter.line_segment([p(0.30, 0.66), p(0.70, 0.66)], stroke);
        }
        NavIcon::Settings => {
            let c = rect.center();
            painter.circle_stroke(c, w * 0.17, stroke);
            for i in 0..8 {
                let ang = (i as f32) * (TAU / 8.0);
                let inner = c + vec2(ang.cos(), ang.sin()) * (w * 0.25);
                let outer = c + vec2(ang.cos(), ang.sin()) * (w * 0.38);
                painter.line_segment([inner, outer], stroke);
            }
        }
        NavIcon::Guides => {
            let book = Rect::from_min_max(p(0.22, 0.18), p(0.78, 0.84));
            painter.rect_stroke(book, CornerRadius::same(2), stroke, StrokeKind::Middle);
            painter.line_segment([p(0.36, 0.38), p(0.64, 0.38)], stroke);
            painter.line_segment([p(0.36, 0.54), p(0.56, 0.54)], stroke);
        }
    }
}

/// Draws a 5-point star (filled when favorite, stroked when not).
pub fn paint_star(painter: &Painter, center: Pos2, outer_r: f32, filled: bool, color: Color32) {
    let inner_r = outer_r * 0.45;
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let angle = -std::f32::consts::FRAC_PI_2 + (i as f32) * (TAU / 10.0);
        let r = if i % 2 == 0 { outer_r } else { inner_r };
        pts.push(center + vec2(angle.cos() * r, angle.sin() * r));
    }
    if filled {
        painter.add(Shape::convex_polygon(pts.clone(), color, Stroke::NONE));
        // Paint center pentagon & spikes cleanly via fan triangles from center.
        for i in 0..10 {
            let a = pts[i];
            let b = pts[(i + 1) % 10];
            painter.add(Shape::convex_polygon(vec![center, a, b], color, Stroke::NONE));
        }
    } else {
        pts.push(pts[0]);
        painter.add(Shape::line(pts, Stroke::new(1.5_f32, color)));
    }
}

/// Paints the top-right chrome utility icons (`device`, `help`, `refresh`, `search`, `dots`, `collapse`, `edit`).
pub fn paint_small_icon(painter: &Painter, rect: Rect, kind: &str, color: Color32) {
    let stroke = Stroke::new(1.5_f32, color);
    let w = rect.width();
    let h = rect.height();
    let p = |nx: f32, ny: f32| pos2(rect.left() + nx * w, rect.top() + ny * h);

    match kind {
        "device" => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.12, 0.18), p(0.88, 0.68)),
                CornerRadius::same(2),
                stroke,
                StrokeKind::Middle,
            );
            painter.line_segment([p(0.32, 0.84), p(0.68, 0.84)], stroke);
        }
        "help" => {
            painter.circle_stroke(rect.center(), w * 0.40, stroke);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "?",
                FontId::proportional(w * 0.62),
                color,
            );
        }
        "refresh" => {
            let c = rect.center();
            let r = w * 0.34;
            let mut arc = Vec::with_capacity(14);
            for i in 0..=12 {
                let t = -0.6 + (i as f32 / 12.0) * (TAU * 0.78);
                arc.push(c + vec2(t.cos() * r, t.sin() * r));
            }
            painter.add(Shape::line(arc, stroke));
            painter.line_segment([p(0.78, 0.18), p(0.78, 0.40)], stroke);
            painter.line_segment([p(0.58, 0.36), p(0.78, 0.40)], stroke);
        }
        "search" => {
            painter.circle_stroke(p(0.44, 0.44), w * 0.28, stroke);
            painter.line_segment([p(0.66, 0.66), p(0.88, 0.88)], stroke);
        }
        "dots" => {
            for ny in [0.24, 0.50, 0.76] {
                painter.circle_filled(p(0.50, ny), 1.6_f32, color);
            }
        }
        "collapse_left" => {
            painter.add(Shape::line(vec![p(0.56, 0.24), p(0.30, 0.50), p(0.56, 0.76)], stroke));
            painter.add(Shape::line(vec![p(0.80, 0.24), p(0.54, 0.50), p(0.80, 0.76)], stroke));
        }
        "collapse_right" => {
            painter.add(Shape::line(vec![p(0.44, 0.24), p(0.70, 0.50), p(0.44, 0.76)], stroke));
            painter.add(Shape::line(vec![p(0.20, 0.24), p(0.46, 0.50), p(0.20, 0.76)], stroke));
        }
        "edit" => {
            painter.line_segment([p(0.24, 0.76), p(0.72, 0.28)], stroke);
            painter.line_segment([p(0.62, 0.18), p(0.82, 0.38)], stroke);
            painter.line_segment([p(0.20, 0.80), p(0.36, 0.78)], stroke);
        }
        "close" => {
            painter.line_segment([p(0.24, 0.24), p(0.76, 0.76)], stroke);
            painter.line_segment([p(0.76, 0.24), p(0.24, 0.76)], stroke);
        }
        "plus" => {
            painter.line_segment([p(0.50, 0.20), p(0.50, 0.80)], stroke);
            painter.line_segment([p(0.20, 0.50), p(0.80, 0.50)], stroke);
        }
        "play" => {
            painter.add(Shape::convex_polygon(
                vec![p(0.28, 0.18), p(0.82, 0.50), p(0.28, 0.82)],
                color,
                Stroke::NONE,
            ));
        }
        "mini" => {
            // Picture-in-Picture / Mini Player icon: outer frame + inset corner box
            painter.rect_stroke(
                Rect::from_min_max(p(0.10, 0.16), p(0.90, 0.84)),
                CornerRadius::same(2),
                stroke,
                StrokeKind::Middle,
            );
            painter.rect_filled(
                Rect::from_min_max(p(0.46, 0.48), p(0.80, 0.74)),
                CornerRadius::same(1),
                color,
            );
        }
        "expand" => {
            // Restore full window icon: opposite outward corner arrows
            painter.add(Shape::line(vec![p(0.56, 0.16), p(0.84, 0.16), p(0.84, 0.44)], stroke));
            painter.line_segment([p(0.84, 0.16), p(0.54, 0.46)], stroke);
            painter.add(Shape::line(vec![p(0.44, 0.84), p(0.16, 0.84), p(0.16, 0.56)], stroke));
            painter.line_segment([p(0.16, 0.84), p(0.46, 0.54)], stroke);
        }
        "pin" => {
            // Always-on-top pushpin icon
            painter.line_segment([p(0.30, 0.20), p(0.70, 0.20)], stroke);
            painter.line_segment([p(0.36, 0.20), p(0.32, 0.54)], stroke);
            painter.line_segment([p(0.64, 0.20), p(0.68, 0.54)], stroke);
            painter.line_segment([p(0.22, 0.54), p(0.78, 0.54)], stroke);
            painter.line_segment([p(0.50, 0.54), p(0.50, 0.88)], stroke);
        }
        _ => {}
    }
}

/// Paints a clean circular color-only soundboard disc without any interior icon graphic.
pub fn paint_sound_disc(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    fill_color: Color32,
    is_playing: bool,
    is_hovered: bool,
) {
    // Playing halo ring in studio red
    if is_playing {
        painter.circle_stroke(center, radius + 3.0, Stroke::new(3.5_f32, ACCENT_HALO));
    }

    let border_color = if is_playing {
        ACCENT
    } else if is_hovered {
        TEXT_PRIMARY
    } else {
        BORDER_DISC
    };

    let disc_fill = if is_hovered {
        // Subtle lift on hover while keeping the pad strictly color-only.
        Color32::from_rgb(
            fill_color.r().saturating_add(16),
            fill_color.g().saturating_add(16),
            fill_color.b().saturating_add(16),
        )
    } else {
        fill_color
    };

    painter.circle_filled(center, radius, disc_fill);
    painter.circle_stroke(center, radius, Stroke::new(2.0_f32, border_color));
}

/// Custom tactile pill switch matching `.switch-control` in `drafts/interface-draft.html`.
pub fn pill_switch(ui: &mut egui::Ui, label: &str, on: &mut bool, label_before: bool) -> Response {
    let text_galley = ui.painter().layout_no_wrap(
        label.to_ascii_uppercase(),
        FontId::proportional(11.0),
        if *on { TEXT_PRIMARY } else { TEXT_SECONDARY },
    );
    let track_size = vec2(36.0, 20.0);
    let gap = 9.0;
    let total_w = text_galley.size().x + gap + track_size.x + 8.0;
    let total_h = 38.0;

    let (rect, mut response) = ui.allocate_exact_size(vec2(total_w, total_h), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }

    let painter = ui.painter();
    let label_color = if *on || response.hovered() {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };

    let (text_pos, track_rect) = if label_before {
        let tx = rect.left() + 4.0;
        let track_x = tx + text_galley.size().x + gap;
        (
            pos2(tx, rect.center().y - text_galley.size().y * 0.5),
            Rect::from_min_size(pos2(track_x, rect.center().y - track_size.y * 0.5), track_size),
        )
    } else {
        let track_x = rect.left() + 4.0;
        let tx = track_x + track_size.x + gap;
        (
            pos2(tx, rect.center().y - text_galley.size().y * 0.5),
            Rect::from_min_size(pos2(track_x, rect.center().y - track_size.y * 0.5), track_size),
        )
    };

    let track_bg = if *on {
        ACCENT_FILL
    } else {
        Color32::from_rgb(0x2A, 0x2D, 0x36)
    };
    let track_border = if *on {
        ACCENT
    } else if response.hovered() {
        TEXT_SECONDARY
    } else {
        Color32::from_rgb(0x3F, 0x44, 0x52)
    };
    painter.rect(
        track_rect,
        CornerRadius::same(10),
        track_bg,
        Stroke::new(1.0_f32, track_border),
        StrokeKind::Inside,
    );

    let thumb_r = 7.0;
    let thumb_x = if *on {
        track_rect.right() - 10.0
    } else {
        track_rect.left() + 10.0
    };
    let thumb_color = if *on { TEXT_ON_ACCENT } else { TEXT_CHIP };
    painter.circle_filled(pos2(thumb_x, track_rect.center().y), thumb_r, thumb_color);

    let text_galley = ui.painter().layout_no_wrap(
        label.to_ascii_uppercase(),
        FontId::proportional(11.0),
        label_color,
    );
    painter.galley(text_pos, text_galley, label_color);

    if response.has_focus() {
        painter.rect_stroke(
            rect.shrink(1.0),
            CornerRadius::same(6),
            Stroke::new(2.0_f32, ACCENT),
            StrokeKind::Inside,
        );
    }

    response
}

/// Compact label-free tactile toggle switch (`40x22`) for modal and settings preference rows.
pub fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> Response {
    let track_size = vec2(40.0, 22.0);
    let (track_rect, mut response) = ui.allocate_exact_size(track_size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }

    let painter = ui.painter();
    let track_bg = if *on {
        ACCENT_FILL
    } else {
        Color32::from_rgb(0x2A, 0x2D, 0x36)
    };
    let track_border = if *on {
        ACCENT
    } else if response.hovered() {
        TEXT_SECONDARY
    } else {
        Color32::from_rgb(0x3F, 0x44, 0x52)
    };
    painter.rect(
        track_rect,
        CornerRadius::same(11),
        track_bg,
        Stroke::new(1.0_f32, track_border),
        StrokeKind::Inside,
    );

    let thumb_x = if *on {
        track_rect.right() - 11.0
    } else {
        track_rect.left() + 11.0
    };
    let thumb_color = if *on { TEXT_ON_ACCENT } else { TEXT_CHIP };
    painter.circle_filled(pos2(thumb_x, track_rect.center().y), 7.5, thumb_color);

    if response.has_focus() {
        painter.rect_stroke(
            track_rect.expand(2.0),
            CornerRadius::same(12),
            Stroke::new(1.5_f32, ACCENT),
            StrokeKind::Inside,
        );
    }

    response
}

/// Vertically-centered `38px` styled text input matching VoxClix's dark input surface (`BG_INPUT`).
pub fn styled_text_input(
    ui: &mut egui::Ui,
    value: &mut String,
    hint: &str,
    width: f32,
    active_highlight: bool,
) -> Response {
    let inner_w = (width - 24.0).max(60.0);
    let mut text_resp: Option<Response> = None;

    let stroke_color = if active_highlight {
        ACCENT
    } else {
        BORDER_CHIP
    };

    let frame_resp = egui::Frame::new()
        .fill(BG_INPUT)
        .stroke(Stroke::new(if active_highlight { 1.5_f32 } else { 1.0_f32 }, stroke_color))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.set_min_height(18.0);
            let resp = ui.add_sized(
                vec2(inner_w, 18.0),
                egui::TextEdit::singleline(value)
                    .frame(false)
                    .hint_text(hint),
            );
            text_resp = Some(resp);
        });

    let resp = text_resp.expect("styled_text_input always renders TextEdit");
    if resp.has_focus() && !active_highlight {
        ui.painter().rect_stroke(
            frame_resp.response.rect,
            CornerRadius::same(8),
            Stroke::new(1.5_f32, ACCENT),
            StrokeKind::Inside,
        );
    }
    resp
}

/// Paints a sleek compact audio level VU meter bar.
pub fn paint_vu_bar(ui: &mut egui::Ui, level: f32, width: f32, height: f32, fill: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), BG_INPUT);
    painter.rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0_f32, BORDER_SUBTLE),
        StrokeKind::Inside,
    );
    let clamped = level.clamp(0.0, 1.0);
    if clamped > 0.005 {
        let fill_rect = Rect::from_min_size(
            rect.min,
            vec2(rect.width() * clamped, rect.height()),
        );
        let active_fill = if clamped > 0.92 { FAVORITE_GOLD } else { fill };
        painter.rect_filled(fill_rect, CornerRadius::same(4), active_fill);
    }
}
