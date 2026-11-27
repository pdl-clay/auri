//! Shared drag, resize and zoom frame for the cards on the canvas.
use std::time::{Duration, Instant};

use auro::gpui::{
    App, Bounds, Context, CursorStyle, Div, DragMoveEvent, EntityId, IntoElement, MouseButton,
    MouseDownEvent, Pixels, Point, Render, Size, Stateful, Window, div, px,
};
use auro::prelude::*;
use canvas_types::TerminalId;

use crate::theme::HANDLE;

/// At most one card repaint per display frame while dragging.
pub(crate) const DRAG_NOTIFY_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragMode {
    Move,
    ResizeLeft,
    ResizeRight,
    ResizeTop,
    ResizeBottom,
    ResizeTopLeft,
    ResizeTopRight,
    ResizeBottomLeft,
    ResizeBottomRight,
}

#[derive(Clone, Copy)]
pub(crate) struct DragToken {
    pub mode: DragMode,
    pub card_id: EntityId,
}

impl DragToken {
    pub fn new(mode: DragMode, card_id: EntityId) -> Self {
        Self { mode, card_id }
    }

    /// GPUI broadcasts drag events to every listener of the same type; only the
    /// card that started the drag may apply it.
    pub fn targets(&self, mode: DragMode, card_id: EntityId) -> bool {
        self.mode == mode && self.card_id == card_id
    }
}

impl Render for DragToken {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Clone, Copy)]
struct DragStart {
    mode: DragMode,
    position: Point<Pixels>,
    bounds: Bounds<Pixels>,
}

/// Position, zoom and in-flight drag of one canvas card. The minimum size is
/// per card type: a browser viewport cannot shrink as far as a terminal.
pub(crate) struct CardFrame {
    pub bounds: Bounds<Pixels>,
    pub zoom: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    min_width: f32,
    min_height: f32,
    drag: Option<DragStart>,
    last_drag_notify: Option<Instant>,
}

impl CardFrame {
    pub fn new(
        bounds: Bounds<Pixels>,
        zoom: f32,
        offset_x: f32,
        offset_y: f32,
        min_width: f32,
        min_height: f32,
    ) -> Self {
        Self {
            bounds,
            zoom,
            offset_x,
            offset_y,
            min_width,
            min_height,
            drag: None,
            last_drag_notify: None,
        }
    }

    /// Apply the canvas pan/zoom; returns whether the zoom changed.
    pub fn set_view(&mut self, zoom: f32, offset_x: f32, offset_y: f32) -> bool {
        let zoom_changed = (self.zoom - zoom).abs() > 0.005;
        self.zoom = zoom;
        self.offset_x = offset_x;
        self.offset_y = offset_y;
        zoom_changed
    }

    /// Screen-space `(left, top, width, height)` for the current zoom and pan.
    pub fn screen_rect(&self) -> (f32, f32, f32, f32) {
        (
            f32::from(self.bounds.origin.x) * self.zoom + self.offset_x,
            f32::from(self.bounds.origin.y) * self.zoom + self.offset_y,
            f32::from(self.bounds.size.width) * self.zoom,
            f32::from(self.bounds.size.height) * self.zoom,
        )
    }

    pub fn begin_drag(&mut self, mode: DragMode, position: Point<Pixels>) {
        self.drag = Some(DragStart {
            mode,
            position,
            bounds: self.bounds,
        });
        self.last_drag_notify = None;
    }

    /// Move or resize the frame from a drag event. Returns true only when the
    /// bounds changed.
    pub fn apply_drag(
        &mut self,
        event: &DragMoveEvent<DragToken>,
        entity_id: EntityId,
        cx: &App,
    ) -> bool {
        let Some(start) = self.drag else {
            return false;
        };
        if !event.drag(cx).targets(start.mode, entity_id) {
            return false;
        }
        let zoom = self.zoom.max(0.01);
        let dx = (f32::from(event.event.position.x) - f32::from(start.position.x)) / zoom;
        let dy = (f32::from(event.event.position.y) - f32::from(start.position.y)) / zoom;
        let bounds = next_bounds(
            start.bounds,
            start.mode,
            dx,
            dy,
            self.min_width,
            self.min_height,
        );
        if bounds == self.bounds {
            return false;
        }
        self.bounds = bounds;
        true
    }

    /// Rate-limits the card's own repaint while a drag is in flight.
    pub fn notify_due(&mut self) -> bool {
        let now = Instant::now();
        let due = self
            .last_drag_notify
            .map_or(true, |last| now.duration_since(last) >= DRAG_NOTIFY_INTERVAL);
        if due {
            self.last_drag_notify = Some(now);
        }
        due
    }

    /// End any active move/resize gesture. Returns whether one was active.
    pub fn end_drag(&mut self) -> bool {
        let active = self.drag.take().is_some();
        if active {
            self.last_drag_notify = None;
        }
        active
    }
}

/// Resize one axis. Start edges may cross the canvas origin: the canvas pans
/// and cards can live at negative coordinates, so only the minimum size is a
/// real limit.
pub(crate) fn resize_axis(
    origin: f32,
    size: f32,
    delta: f32,
    min_size: f32,
    from_start: bool,
) -> (f32, f32) {
    if from_start {
        let step = delta.min(size - min_size);
        (origin + step, size - step)
    } else {
        (origin, (size + delta).max(min_size))
    }
}

pub(crate) fn next_bounds(
    start: Bounds<Pixels>,
    mode: DragMode,
    dx: f32,
    dy: f32,
    min_width: f32,
    min_height: f32,
) -> Bounds<Pixels> {
    let x = f32::from(start.origin.x);
    let y = f32::from(start.origin.y);
    let w = f32::from(start.size.width);
    let h = f32::from(start.size.height);
    let (nx, ny, nw, nh) = match mode {
        DragMode::Move => (x + dx, y + dy, w, h),
        DragMode::ResizeLeft => {
            let (nx, nw) = resize_axis(x, w, dx, min_width, true);
            (nx, y, nw, h)
        }
        DragMode::ResizeRight => {
            let (_, nw) = resize_axis(x, w, dx, min_width, false);
            (x, y, nw, h)
        }
        DragMode::ResizeTop => {
            let (ny, nh) = resize_axis(y, h, dy, min_height, true);
            (x, ny, w, nh)
        }
        DragMode::ResizeBottom => {
            let (_, nh) = resize_axis(y, h, dy, min_height, false);
            (x, y, w, nh)
        }
        DragMode::ResizeTopLeft => {
            let (nx, nw) = resize_axis(x, w, dx, min_width, true);
            let (ny, nh) = resize_axis(y, h, dy, min_height, true);
            (nx, ny, nw, nh)
        }
        DragMode::ResizeTopRight => {
            let (_, nw) = resize_axis(x, w, dx, min_width, false);
            let (ny, nh) = resize_axis(y, h, dy, min_height, true);
            (x, ny, nw, nh)
        }
        DragMode::ResizeBottomLeft => {
            let (nx, nw) = resize_axis(x, w, dx, min_width, true);
            let (_, nh) = resize_axis(y, h, dy, min_height, false);
            (nx, y, nw, nh)
        }
        DragMode::ResizeBottomRight => {
            let (_, nw) = resize_axis(x, w, dx, min_width, false);
            let (_, nh) = resize_axis(y, h, dy, min_height, false);
            (x, y, nw, nh)
        }
    };
    Bounds::new(Point::new(px(nx), px(ny)), Size::new(px(nw), px(nh)))
}

/// One of the eight resize edges/corners of a card. The press and drag-move
/// behaviour belongs to the card, so both arrive as closures.
pub(crate) fn resize_handle<T: 'static>(
    cx: &mut Context<T>,
    id: TerminalId,
    mode: DragMode,
    entity_id: EntityId,
    connect_mode: bool,
    top_inset: f32,
    on_press: impl Fn(&mut T, Point<Pixels>, &mut Window, &mut Context<T>) + Clone + 'static,
    on_drag: impl Fn(&mut T, &DragMoveEvent<DragToken>, EntityId, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let (element_id, cursor): ((&str, u64), CursorStyle) = match mode {
        DragMode::Move => unreachable!("only resize modes have handles"),
        DragMode::ResizeLeft => (("resize-left", id), CursorStyle::ResizeLeftRight),
        DragMode::ResizeRight => (("resize-right", id), CursorStyle::ResizeLeftRight),
        DragMode::ResizeTop => (("resize-top", id), CursorStyle::ResizeUpDown),
        DragMode::ResizeBottom => (("resize-bottom", id), CursorStyle::ResizeUpDown),
        DragMode::ResizeTopLeft => (("resize-top-left", id), CursorStyle::ResizeUpRightDownLeft),
        DragMode::ResizeTopRight => (("resize-top-right", id), CursorStyle::ResizeUpLeftDownRight),
        DragMode::ResizeBottomLeft => (("resize-bottom-left", id), CursorStyle::ResizeUpLeftDownRight),
        DragMode::ResizeBottomRight => (("resize-bottom-right", id), CursorStyle::ResizeUpRightDownLeft),
    };
    let mut handle = div().absolute().id(element_id).cursor(if connect_mode {
        CursorStyle::Crosshair
    } else {
        cursor
    });
    handle = match mode {
        DragMode::Move => unreachable!("only resize modes have handles"),
        DragMode::ResizeLeft => handle.left_0().top(px(top_inset)).bottom_0().w(px(HANDLE)),
        DragMode::ResizeRight => handle.right_0().top(px(top_inset)).bottom_0().w(px(HANDLE)),
        DragMode::ResizeTop => handle.top_0().left(px(HANDLE)).right(px(HANDLE)).h(px(HANDLE)),
        DragMode::ResizeBottom => handle.bottom_0().left(px(HANDLE)).right(px(HANDLE)).h(px(HANDLE)),
        DragMode::ResizeTopLeft => handle.left_0().top_0().w(px(18.0)).h(px(18.0)),
        DragMode::ResizeTopRight => handle.right_0().top_0().w(px(HANDLE)).h(px(HANDLE)),
        DragMode::ResizeBottomLeft => handle.left_0().bottom_0().w(px(18.0)).h(px(18.0)),
        DragMode::ResizeBottomRight => handle.right_0().bottom_0().w(px(HANDLE)).h(px(HANDLE)),
    };
    handle
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                on_press(this, event.position, window, cx);
            }),
        )
        .on_drag(DragToken::new(mode, entity_id), |token, _, _, cx| {
            cx.new(|_| *token)
        })
        .on_drag_move(
            cx.listener(move |this, event: &DragMoveEvent<DragToken>, _, cx| {
                on_drag(this, event, entity_id, cx);
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::{CardFrame, DragMode, DragToken, next_bounds, resize_axis};
    use auro::gpui::{Bounds, EntityId, Point, Size, px};

    #[test]
    fn move_and_resize_modes_change_the_expected_edges() {
        let start = Bounds::new(
            Point::new(px(10.0), px(20.0)),
            Size::new(px(300.0), px(200.0)),
        );
        let moved = next_bounds(start, DragMode::Move, 5.0, 7.0, 240.0, 140.0);
        assert_eq!(
            (f32::from(moved.origin.x), f32::from(moved.origin.y)),
            (15.0, 27.0)
        );
        let left = next_bounds(start, DragMode::ResizeLeft, 100.0, 0.0, 240.0, 140.0);
        assert_eq!(
            (f32::from(left.origin.x), f32::from(left.size.width)),
            (70.0, 240.0)
        );
        let bottom = next_bounds(start, DragMode::ResizeBottom, 0.0, -1000.0, 240.0, 140.0);
        assert_eq!(f32::from(bottom.size.height), 140.0);
    }

    #[test]
    fn screen_rect_applies_zoom_and_pan() {
        let frame = CardFrame::new(
            Bounds::new(
                Point::new(px(10.0), px(20.0)),
                Size::new(px(300.0), px(200.0)),
            ),
            0.5,
            7.0,
            9.0,
            240.0,
            140.0,
        );
        assert_eq!(frame.screen_rect(), (12.0, 19.0, 150.0, 100.0));
    }

    #[test]
    fn drag_token_only_matches_its_mode_and_card() {
        let token = DragToken::new(DragMode::Move, EntityId::from(7));
        assert!(token.targets(DragMode::Move, EntityId::from(7)));
        assert!(!token.targets(DragMode::ResizeLeft, EntityId::from(7)));
        assert!(!token.targets(DragMode::Move, EntityId::from(8)));
    }

    #[test]
    fn drag_token_targets_only_its_own_card() {
        let card_a = EntityId::from(1);
        let card_b = EntityId::from(2);
        let token = DragToken::new(DragMode::Move, card_b);
        assert!(token.targets(DragMode::Move, card_b));
        assert!(!token.targets(DragMode::Move, card_a));
        assert!(!token.targets(DragMode::ResizeLeft, card_b));
    }

    #[test]
    fn resizing_edges_keeps_minimum_size_but_not_the_canvas_origin() {
        let (origin, size) = resize_axis(100.0, 640.0, -40.0, 240.0, true);
        assert_eq!((origin, size), (60.0, 680.0));
        let (origin, size) = resize_axis(100.0, 400.0, -500.0, 240.0, true);
        assert_eq!((origin, size), (-400.0, 900.0));
        let (origin, size) = resize_axis(-672.0, 935.0, 500.0, 240.0, true);
        assert_eq!((origin, size), (-172.0, 435.0));
        let (_, size) = resize_axis(100.0, 640.0, -40.0, 240.0, false);
        assert_eq!(size, 600.0);
    }
}
