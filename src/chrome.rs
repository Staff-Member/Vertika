//! Vertika's own window frame: the system title bar is turned off and the
//! app's top bar takes its place, with the V logo, window buttons, dragging
//! (and Windows snapping) from empty space, double-click to maximize, and
//! resizing from the window edges.

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, CursorIcon, Rect, ResizeDirection, Sense, Stroke, TextureHandle,
    TextureOptions, Ui, ViewportCommand, vec2,
};

/// Height of the title bar area, and of the window buttons.
pub const BAR_H: f32 = 40.0;
const BUTTON_W: f32 = 46.0;
/// How close to the window's edge the pointer resizes it.
const EDGE: f32 = 6.0;

/// The V logo as a texture (loaded once per context).
pub fn logo(ctx: &egui::Context) -> TextureHandle {
    let id = egui::Id::unique("vertika_logo");
    if let Some(t) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) {
        return t;
    }
    let img = image::load_from_memory(include_bytes!("../assets/vertika-256.png"))
        .map(|i| i.into_rgba8())
        .unwrap_or_default();
    let size = [img.width() as usize, img.height() as usize];
    let tex = ctx.load_texture("vertika_logo", ColorImage::from_rgba_unmultiplied(size, &img), TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    tex
}

fn maximized(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false))
}

fn fullscreen(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
}

/// Makes `rect` (the bar's empty space) move the window: drag to move or
/// snap, double-click to maximize or restore. Call it before adding the
/// bar's widgets, which then take precedence.
pub fn drag_area(ui: &mut Ui, rect: Rect) {
    let resp = ui.interact(rect, ui.scope_id().with("window_drag"), Sense::click_and_drag());
    if resp.double_clicked() {
        let max = maximized(ui.ctx());
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!max));
    } else if resp.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

/// Minimize, maximize/restore and close, right to left (add them in a
/// right-to-left layout).
pub fn window_buttons(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let fg = ui.visuals().text_color();
    let button = |ui: &mut Ui, hover: Color32| {
        let (rect, resp) = ui.allocate_exact_size(vec2(BUTTON_W, BAR_H), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::ZERO, hover);
        }
        (rect, resp)
    };
    ui.spacing_mut().item_spacing.x = 0.0;
    let (rect, close) = button(ui, Color32::from_rgb(196, 43, 28));
    let c = rect.center();
    let stroke = Stroke::new(1.2, if close.hovered() { Color32::WHITE } else { fg });
    ui.painter().line_segment([c + vec2(-5.0, -5.0), c + vec2(5.0, 5.0)], stroke);
    ui.painter().line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], stroke);
    if close.on_hover_text("Close").clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    let hover = ui.visuals().widgets.hovered.weak_bg_fill;
    let max = maximized(&ctx);
    let (rect, resp) = button(ui, hover);
    let c = rect.center();
    let stroke = Stroke::new(1.0, fg);
    if max {
        // Restore: two overlapping squares.
        let back = Rect::from_min_size(c + vec2(-3.0, -6.0), vec2(9.0, 9.0));
        ui.painter().line_segment([back.left_top(), back.right_top()], stroke);
        ui.painter().line_segment([back.right_top(), back.right_bottom()], stroke);
        let front = Rect::from_min_size(c + vec2(-6.0, -3.0), vec2(9.0, 9.0));
        ui.painter().rect_stroke(front, CornerRadius::ZERO, stroke, egui::StrokeKind::Inside);
    } else {
        let r = Rect::from_center_size(c, vec2(10.0, 10.0));
        ui.painter().rect_stroke(r, CornerRadius::ZERO, stroke, egui::StrokeKind::Inside);
    }
    if resp.on_hover_text(if max { "Restore" } else { "Maximize" }).clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!max));
    }

    let (rect, resp) = button(ui, hover);
    let c = rect.center();
    ui.painter().line_segment([c + vec2(-5.0, 0.0), c + vec2(5.0, 0.0)], stroke);
    if resp.on_hover_text("Minimize").clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    }
}

/// Resizing from the window's edges and corners (the frameless window has
/// no system border). Call once per frame.
pub fn resize_edges(ctx: &egui::Context) {
    if maximized(ctx) || fullscreen(ctx) || ctx.egui_is_using_pointer() {
        return;
    }
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let r = ctx.content_rect();
    if !r.contains(pos) {
        return;
    }
    let (l, rt, t, b) = (
        pos.x - r.left() < EDGE,
        r.right() - pos.x < EDGE,
        pos.y - r.top() < EDGE,
        r.bottom() - pos.y < EDGE,
    );
    let dir = match (l, rt, t, b) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (_, true, true, _) => ResizeDirection::NorthEast,
        (true, _, _, true) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::West,
        (_, true, ..) => ResizeDirection::East,
        (_, _, true, _) => ResizeDirection::North,
        (_, _, _, true) => ResizeDirection::South,
        _ => return,
    };
    ctx.set_cursor_icon(match dir {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
    });
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
}
