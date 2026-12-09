//! The modern layout's look: its colours, the egui style it sets, and the
//! small widgets its screens share (buttons with icons, chips, switches, key
//! caps, cards) with a set of line icons painted directly, so no image files
//! are needed.

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontId, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui,
    Vec2, pos2, vec2,
};

pub const BG: Color32 = Color32::from_rgb(14, 15, 17);
pub const RAIL: Color32 = Color32::from_rgb(19, 20, 23);
pub const SURFACE: Color32 = Color32::from_rgb(24, 25, 29);
pub const SURFACE2: Color32 = Color32::from_rgb(28, 29, 34);
pub const RAISED: Color32 = Color32::from_rgb(35, 37, 43);
pub const BORDER: Color32 = Color32::from_rgb(42, 44, 50);
pub const BORDER2: Color32 = Color32::from_rgb(46, 48, 54);
pub const TEXT: Color32 = Color32::from_rgb(237, 238, 240);
pub const TEXT2: Color32 = Color32::from_rgb(196, 198, 204);
pub const MUTED: Color32 = Color32::from_rgb(163, 166, 174);
pub const FAINT: Color32 = Color32::from_rgb(138, 141, 150);
pub const ACCENT: Color32 = Color32::from_rgb(56, 100, 232);
pub const ACCENT_TEXT: Color32 = Color32::from_rgb(143, 174, 255);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(29, 42, 77);
/// New and unread things, and notices: text, dots and icons.
pub const NEW: Color32 = ACCENT_TEXT;
/// Badges for new and unread things, with `NEW_TEXT` on them.
pub const NEW_FILL: Color32 = ACCENT;
pub const NEW_TEXT: Color32 = Color32::WHITE;
pub const OK: Color32 = Color32::from_rgb(87, 199, 138);
pub const ERR: Color32 = Color32::from_rgb(255, 138, 122);
pub const WARN_BG: Color32 = ACCENT_SOFT;
pub const WARN_BORDER: Color32 = Color32::from_rgb(52, 74, 135);
pub const WARN_TEXT: Color32 = Color32::from_rgb(205, 218, 255);
/// The smaller details under a notice's title.
pub const WARN_DETAIL: Color32 = Color32::from_rgb(170, 186, 225);

pub fn modern(ctx: &egui::Context) {
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.visuals = egui::Visuals::dark();
        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = SURFACE;
        v.window_stroke = Stroke::new(1.0, BORDER2);
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        v.extreme_bg_color = SURFACE2;
        v.faint_bg_color = SURFACE;
        v.code_bg_color = RAISED;
        v.hyperlink_color = ACCENT_TEXT;
        v.weak_text_color = Some(MUTED);
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.slider_trailing_fill = true;
        let r = CornerRadius::same(8);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = SURFACE;
        w.noninteractive.weak_bg_fill = SURFACE;
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT2);
        w.noninteractive.corner_radius = r;
        w.inactive.bg_fill = RAISED;
        w.inactive.weak_bg_fill = SURFACE2;
        w.inactive.bg_stroke = Stroke::new(1.0, BORDER2);
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        w.inactive.corner_radius = r;
        w.hovered.bg_fill = Color32::from_rgb(48, 51, 60);
        w.hovered.weak_bg_fill = RAISED;
        w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(70, 74, 84));
        w.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        w.hovered.corner_radius = r;
        w.active.bg_fill = ACCENT;
        w.active.weak_bg_fill = Color32::from_rgb(44, 52, 76);
        w.active.bg_stroke = Stroke::new(1.0, ACCENT);
        w.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        w.active.corner_radius = r;
        w.open.weak_bg_fill = RAISED;
        w.open.bg_stroke = Stroke::new(1.0, BORDER2);
        w.open.corner_radius = r;
        style.spacing.button_padding = vec2(10.0, 5.0);
        style.spacing.item_spacing = vec2(8.0, 6.0);
    });
}

// ------------------------------------------------------------------ icons

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Grid,
    List,
    Bell,
    Clock,
    Compass,
    Download,
    Gear,
    Keyboard,
    Folder,
    Search,
    Refresh,
    Play,
    Check,
    Bookmark,
    BookmarkFilled,
    Close,
    Plus,
    Sliders,
    Fullscreen,
    AutoScroll,
    Width,
    ChevronLeft,
    ChevronRight,
    ChevronDown,
    Dots,
    Alert,
    Pause,
    Sort,
    Edit,
}

/// Paints `icon` filling `rect` (drawn on a 24-unit grid, like the mock-up).
pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width().min(rect.height()) / 24.0;
    let o = rect.center() - vec2(12.0 * s, 12.0 * s);
    let p = |x: f32, y: f32| o + vec2(x * s, y * s);
    let w = (1.8 * s).max(1.2);
    let st = Stroke::new(w, color);
    let line = |pts: &[(f32, f32)]| painter.line(pts.iter().map(|&(x, y)| p(x, y)).collect(), st);
    let rect_at = |x: f32, y: f32, w: f32, h: f32, r: f32| {
        painter.rect_stroke(Rect::from_min_size(p(x, y), vec2(w * s, h * s)), CornerRadius::same((r * s) as u8), st, StrokeKind::Middle)
    };
    let circle = |x: f32, y: f32, r: f32| painter.circle_stroke(p(x, y), r * s, st);
    match icon {
        Icon::Grid => {
            rect_at(3.0, 3.0, 7.0, 7.0, 1.5);
            rect_at(14.0, 3.0, 7.0, 7.0, 1.5);
            rect_at(3.0, 14.0, 7.0, 7.0, 1.5);
            rect_at(14.0, 14.0, 7.0, 7.0, 1.5);
        }
        Icon::List => {
            for y in [6.0, 12.0, 18.0] {
                line(&[(8.0, y), (21.0, y)]);
                painter.circle_filled(p(3.5, y), 1.2 * s, color);
            }
        }
        Icon::Bell => {
            line(&[(4.0, 17.0), (6.0, 14.0), (6.0, 9.0), (7.5, 5.5), (12.0, 3.5), (16.5, 5.5), (18.0, 9.0), (18.0, 14.0), (20.0, 17.0), (4.0, 17.0)]);
            line(&[(10.0, 20.5), (12.0, 21.5), (14.0, 20.5)]);
        }
        Icon::Clock => {
            circle(12.0, 12.0, 9.0);
            line(&[(12.0, 7.0), (12.0, 12.0), (15.0, 14.0)]);
        }
        Icon::Compass => {
            circle(12.0, 12.0, 9.0);
            line(&[(15.5, 8.5), (13.5, 13.5), (8.5, 15.5), (10.5, 10.5), (15.5, 8.5)]);
        }
        Icon::Download => {
            line(&[(12.0, 4.0), (12.0, 15.0)]);
            line(&[(7.0, 10.0), (12.0, 15.0), (17.0, 10.0)]);
            line(&[(5.0, 20.0), (19.0, 20.0)]);
        }
        Icon::Gear => {
            circle(12.0, 12.0, 3.0);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let (sn, cs) = a.sin_cos();
                line(&[(12.0 + cs * 6.0, 12.0 + sn * 6.0), (12.0 + cs * 9.5, 12.0 + sn * 9.5)]);
            }
            circle(12.0, 12.0, 6.5);
        }
        Icon::Keyboard => {
            rect_at(2.0, 6.0, 20.0, 12.0, 2.0);
            for x in [6.0, 10.0, 14.0, 18.0] {
                painter.circle_filled(p(x, 10.0), 0.9 * s, color);
            }
            line(&[(7.0, 14.0), (17.0, 14.0)]);
        }
        Icon::Folder => {
            line(&[(3.0, 7.0), (3.0, 18.0), (21.0, 18.0), (21.0, 9.0), (11.0, 9.0), (9.0, 6.0), (3.0, 6.0), (3.0, 7.0)]);
        }
        Icon::Search => {
            circle(11.0, 11.0, 7.0);
            line(&[(16.0, 16.0), (20.5, 20.5)]);
        }
        Icon::Refresh => {
            let pts: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let a = (-40.0 + i as f32 * 14.5_f32).to_radians();
                    p(12.0 + 9.0 * a.cos(), 12.0 + 9.0 * a.sin())
                })
                .collect();
            painter.line(pts, st);
            line(&[(21.0, 4.0), (19.0, 9.0), (14.5, 7.0)]);
        }
        Icon::Play => {
            painter.add(egui::Shape::convex_polygon(vec![p(8.0, 5.0), p(19.0, 12.0), p(8.0, 19.0)], color, Stroke::NONE));
        }
        Icon::Check => {
            line(&[(5.0, 12.5), (10.0, 17.0), (19.0, 7.0)]);
        }
        Icon::Bookmark => {
            line(&[(6.0, 4.0), (18.0, 4.0), (18.0, 21.0), (12.0, 17.0), (6.0, 21.0), (6.0, 4.0)]);
        }
        Icon::BookmarkFilled => {
            painter.add(egui::Shape::convex_polygon(vec![p(6.0, 4.0), p(18.0, 4.0), p(18.0, 21.0), p(12.0, 17.0)], color, Stroke::NONE));
            painter.add(egui::Shape::convex_polygon(vec![p(6.0, 4.0), p(12.0, 17.0), p(6.0, 21.0)], color, Stroke::NONE));
        }
        Icon::Close => {
            line(&[(6.0, 6.0), (18.0, 18.0)]);
            line(&[(18.0, 6.0), (6.0, 18.0)]);
        }
        Icon::Plus => {
            line(&[(12.0, 5.0), (12.0, 19.0)]);
            line(&[(5.0, 12.0), (19.0, 12.0)]);
        }
        Icon::Sliders => {
            line(&[(4.0, 6.0), (20.0, 6.0)]);
            line(&[(4.0, 12.0), (20.0, 12.0)]);
            line(&[(4.0, 18.0), (20.0, 18.0)]);
            for (x, y) in [(16.0, 6.0), (9.0, 12.0), (14.0, 18.0)] {
                painter.circle_filled(p(x, y), 2.6 * s, color);
            }
        }
        Icon::Fullscreen => {
            line(&[(4.0, 9.0), (4.0, 4.0), (9.0, 4.0)]);
            line(&[(15.0, 4.0), (20.0, 4.0), (20.0, 9.0)]);
            line(&[(4.0, 15.0), (4.0, 20.0), (9.0, 20.0)]);
            line(&[(15.0, 20.0), (20.0, 20.0), (20.0, 15.0)]);
        }
        Icon::AutoScroll => {
            line(&[(7.0, 6.0), (12.0, 11.0), (17.0, 6.0)]);
            line(&[(7.0, 13.0), (12.0, 18.0), (17.0, 13.0)]);
        }
        Icon::Width => {
            line(&[(3.0, 12.0), (21.0, 12.0)]);
            line(&[(7.0, 8.0), (3.0, 12.0), (7.0, 16.0)]);
            line(&[(17.0, 8.0), (21.0, 12.0), (17.0, 16.0)]);
        }
        Icon::ChevronLeft => {
            line(&[(15.0, 6.0), (9.0, 12.0), (15.0, 18.0)]);
        }
        Icon::ChevronRight => {
            line(&[(9.0, 6.0), (15.0, 12.0), (9.0, 18.0)]);
        }
        Icon::ChevronDown => {
            line(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]);
        }
        Icon::Dots => {
            for y in [5.0, 12.0, 19.0] {
                painter.circle_filled(p(12.0, y), 1.7 * s, color);
            }
        }
        Icon::Alert => {
            line(&[(12.0, 3.5), (22.0, 20.5), (2.0, 20.5), (12.0, 3.5)]);
            line(&[(12.0, 9.5), (12.0, 14.0)]);
            painter.circle_filled(p(12.0, 17.3), 1.1 * s, color);
        }
        Icon::Pause => {
            line(&[(9.0, 5.0), (9.0, 19.0)]);
            line(&[(15.0, 5.0), (15.0, 19.0)]);
        }
        Icon::Sort => {
            line(&[(7.0, 4.0), (7.0, 20.0)]);
            line(&[(3.0, 16.0), (7.0, 20.0), (11.0, 16.0)]);
            line(&[(17.0, 20.0), (17.0, 4.0)]);
            line(&[(13.0, 8.0), (17.0, 4.0), (21.0, 8.0)]);
        }
        Icon::Edit => {
            line(&[(17.0, 4.0), (20.0, 7.0), (9.0, 18.0), (5.0, 19.0), (6.0, 15.0), (17.0, 4.0)]);
            line(&[(14.5, 6.5), (17.5, 9.5)]);
        }
    }
}

// ---------------------------------------------------------------- widgets

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Blue, for the one main action.
    Primary,
    /// A raised surface with a border.
    Secondary,
    /// Text and icon only, filled on hover.
    Ghost,
    /// Like `Ghost` but showing as chosen.
    Selected,
}

/// Whether a button is held down right now (it then looks pressed).
pub fn pressed(resp: &Response) -> bool {
    resp.is_pointer_button_down_on()
}

/// A button's shape: a touch smaller while it's held down.
pub fn press_rect(rect: Rect, resp: &Response) -> Rect {
    if pressed(resp) { rect.shrink(2.0) } else { rect }
}

/// A button's fill: darker while it's held down.
pub fn press_fill(fill: Color32, resp: &Response) -> Color32 {
    if !pressed(resp) {
        return fill;
    }
    if fill.a() == 0 {
        return SURFACE2;
    }
    let d = |c: u8| (c as f32 * 0.72) as u8;
    Color32::from_rgba_premultiplied(d(fill.r()), d(fill.g()), d(fill.b()), fill.a())
}

/// A button with an optional icon, painted in the modern style.
pub fn button(ui: &mut Ui, icon: Option<Icon>, text: &str, kind: Kind) -> Response {
    sized_button(ui, icon, text, kind, 32.0)
}

pub fn sized_button(ui: &mut Ui, icon: Option<Icon>, text: &str, kind: Kind, height: f32) -> Response {
    let font = FontId::proportional(if height >= 40.0 { 15.0 } else { 13.5 });
    let fg = match kind {
        Kind::Primary => Color32::WHITE,
        Kind::Selected => Color32::WHITE,
        _ => TEXT,
    };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let icon_w = if icon.is_some() { 16.0 } else { 0.0 };
    let gap = if icon.is_some() && !text.is_empty() { 8.0 } else { 0.0 };
    let pad = if text.is_empty() { (height - icon_w) / 2.0 } else { 12.0 };
    let size = vec2(pad * 2.0 + icon_w + gap + galley.size().x, height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let (fill, stroke) = match kind {
            Kind::Primary => (if hovered { Color32::from_rgb(74, 118, 245) } else { ACCENT }, Stroke::NONE),
            Kind::Secondary => (if hovered { RAISED } else { SURFACE2 }, Stroke::new(1.0, BORDER2)),
            Kind::Ghost => (if hovered { RAISED } else { Color32::TRANSPARENT }, Stroke::NONE),
            Kind::Selected => (RAISED, Stroke::NONE),
        };
        let painter = ui.painter();
        painter.rect(press_rect(rect, &resp), CornerRadius::same(8), press_fill(fill, &resp), stroke, StrokeKind::Inside);
        let mut x = rect.left() + pad;
        if let Some(i) = icon {
            paint_icon(painter, Rect::from_center_size(pos2(x + 8.0, rect.center().y), vec2(16.0, 16.0)), i, fg);
            x += icon_w + gap;
        }
        painter.galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, fg);
    }
    resp
}

/// An icon-only button (`label` is its tooltip and accessible name).
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str) -> Response {
    icon_button_colored(ui, icon, label, MUTED, 32.0)
}

pub fn icon_button_colored(ui: &mut Ui, icon: Icon, label: &str, color: Color32, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        if hovered {
            ui.painter().rect_filled(press_rect(rect, &resp), CornerRadius::same(7), press_fill(RAISED, &resp));
        }
        let c = if hovered { TEXT } else { color };
        paint_icon(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(size * 0.5)), icon, c);
    }
    resp.on_hover_text(label)
}

/// A rounded filter chip; `on` shows it as chosen.
pub fn chip(ui: &mut Ui, text: &str, on: bool) -> Response {
    // Laid out once, in the placeholder color the painter fills in.
    let galley = ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(13.0), Color32::PLACEHOLDER);
    let size = vec2(galley.size().x + 24.0, 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let (fill, stroke, fg) = if on {
            (ACCENT_SOFT, Stroke::new(1.0, ACCENT), Color32::from_rgb(220, 229, 255))
        } else if resp.hovered() {
            (RAISED, Stroke::new(1.0, BORDER2), TEXT)
        } else {
            (Color32::TRANSPARENT, Stroke::new(1.0, BORDER2), TEXT2)
        };
        ui.painter().rect(press_rect(rect, &resp), CornerRadius::same(15), press_fill(fill, &resp), stroke, StrokeKind::Inside);
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, fg);
    }
    resp
}

/// A small badge (count or label) with its own colours.
pub fn badge(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(11.5), fg);
    let size = vec2(galley.size().x + 14.0, 19.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, fg);
    resp
}

/// Paints a badge at a point (its top-left), returning its rect.
pub fn paint_badge(painter: &egui::Painter, at: Pos2, text: &str, fill: Color32, fg: Color32) -> Rect {
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::proportional(12.0), fg);
    let rect = Rect::from_min_size(at, vec2(galley.size().x + 14.0, 20.0));
    painter.rect_filled(rect, CornerRadius::same(10), fill);
    painter.galley(rect.center() - galley.size() / 2.0, galley, fg);
    rect
}

/// A key cap ("Ctrl K").
pub fn kbd(ui: &mut Ui, text: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), FontId::monospace(11.5), TEXT2);
    let size = vec2(galley.size().x + 10.0, 20.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect(rect, CornerRadius::same(4), RAISED, Stroke::new(1.0, Color32::from_rgb(51, 54, 61)), StrokeKind::Inside);
    painter.line_segment([rect.left_bottom() + vec2(2.0, -0.5), rect.right_bottom() + vec2(-2.0, -0.5)], Stroke::new(1.5, Color32::from_rgb(60, 63, 70)));
    painter.galley(rect.center() - galley.size() / 2.0, galley, TEXT2);
    resp
}

/// An on/off switch. Returns its response (changed when flipped).
pub fn switch(ui: &mut Ui, on: &mut bool) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(38.0, 22.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let t = ui.ctx().animate_bool(resp.id, *on);
    let fill = lerp_color(Color32::from_rgb(58, 61, 68), ACCENT, t);
    ui.painter().rect_filled(rect, CornerRadius::same(11), fill);
    let x = egui::lerp(rect.left() + 11.0..=rect.right() - 11.0, t);
    ui.painter().circle_filled(pos2(x, rect.center().y), 8.0, Color32::WHITE);
    resp
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// A segmented choice: one of `options`, as connected buttons.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> Response {
    let font = FontId::proportional(13.0);
    // Each label laid out once (placeholder color, filled in when painted).
    let galleys: Vec<_> = options.iter().map(|(_, t)| ui.painter().layout_no_wrap(t.to_string(), font.clone(), Color32::PLACEHOLDER)).collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 24.0).collect();
    let total: f32 = widths.iter().sum::<f32>() + 6.0;
    let (rect, mut resp) = ui.allocate_exact_size(vec2(total, 34.0), Sense::hover());
    let painter = ui.painter().clone();
    painter.rect(rect, CornerRadius::same(9), BG, Stroke::new(1.0, BORDER), StrokeKind::Inside);
    let mut x = rect.left() + 3.0;
    for (i, ((v, _), galley)) in options.iter().zip(galleys).enumerate() {
        let r = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(widths[i], rect.height() - 6.0));
        let id = resp.id.with(i);
        let b = ui.interact(r, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let on = *value == *v;
        if b.clicked() && !on {
            *value = *v;
            resp.mark_changed();
        }
        let fill = if on {
            Color32::from_rgb(42, 60, 110)
        } else if b.hovered() {
            RAISED
        } else {
            Color32::TRANSPARENT
        };
        painter.rect_filled(r, CornerRadius::same(7), fill);
        let fg = if on { Color32::WHITE } else { TEXT2 };
        painter.galley(r.center() - galley.size() / 2.0, galley, fg);
        x += widths[i];
    }
    resp
}

/// A raised card around `add`.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::NONE
        .fill(Color32::from_rgb(20, 21, 24))
        .stroke(Stroke::new(1.0, Color32::from_rgb(35, 37, 42)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A small uppercase heading for a group of controls.
pub fn section_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).size(11.5).strong().color(FAINT));
}

/// A heading of a screen.
pub fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(22.0).strong().color(TEXT));
}

/// A thin horizontal rule.
pub fn rule(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, Color32::from_rgb(31, 33, 37));
}

/// Colours for cover placeholders, picked by a series id.
pub fn placeholder(id: i64) -> Color32 {
    const COLORS: [Color32; 8] = [
        Color32::from_rgb(47, 62, 102),
        Color32::from_rgb(91, 58, 74),
        Color32::from_rgb(60, 90, 62),
        Color32::from_rgb(46, 74, 96),
        Color32::from_rgb(78, 58, 102),
        Color32::from_rgb(46, 91, 91),
        Color32::from_rgb(107, 46, 46),
        Color32::from_rgb(58, 78, 102),
    ];
    COLORS[id.rem_euclid(COLORS.len() as i64) as usize]
}
