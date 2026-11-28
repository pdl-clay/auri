//! A canvas card showing one headless Chromium as a live screencast.
//!
//! The UI thread never launches or talks to Chromium: [`BrowserSession::spawn`]
//! owns a worker thread, and [`BrowserCard::new`] returns immediately. Frames,
//! snapshots and failures arrive on an async channel drained by a GPUI task.
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use auro::gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Div, DragMoveEvent, Entity, EntityId,
    ImageSource, MouseButton, MouseDownEvent, MouseUpEvent, ObjectFit, Pixels, Point, Render,
    RenderImage, ScrollWheelEvent, Stateful, Subscription, WeakEntity, Window, div, img, px, rgb,
    svg,
};
use auro::prelude::*;
use canvas_types::{BrowserState, ConnectionTarget, TerminalId, WorkspaceId};
use gpui_component::button::{Button, ButtonVariant, ButtonVariants, DropdownButton};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{PopupMenu, PopupMenuItem};

use crate::browser::{self, BrowserClient};
use crate::browser_session::{
    BrowserEvent, BrowserOp, BrowserOutcome, BrowserSession, BrowserSnapshot,
};
use crate::canvas::Canvas;
use crate::card_frame::{CardFrame, DragMode, DragToken, resize_handle};
use crate::theme::*;

/// How long a UI-initiated command may wait for the worker before reporting a
/// timeout. Header buttons use the non-blocking `send` path instead.
const BROWSER_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserStatus {
    Starting,
    Live,
    Unavailable(String),
}

/// An embedded browser card. Its page, client and geometry are mirrored into
/// the persisted store by the canvas.
pub struct BrowserCard {
    pub id: TerminalId,
    pub workspace_id: WorkspaceId,
    frame: CardFrame,
    selected: bool,
    connect_mode: bool,
    connect_source: bool,
    canvas: WeakEntity<Canvas>,
    client: &'static BrowserClient,
    name: String,
    url: String,
    address_text: String,
    address_focused: bool,
    /// The reason the last address-bar Enter was refused, shown next to the
    /// field until a navigation starts.
    address_error: Option<String>,
    snapshot: Option<BrowserSnapshot>,
    status: BrowserStatus,
    image: Option<Arc<RenderImage>>,
    session: Option<BrowserSession>,
    address: Option<Entity<InputState>>,
    address_subscription: Option<Subscription>,
}

fn profile_nonce() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default()
}

/// Host part of a URL, which is what the header has room to show.
fn url_host(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = without_scheme.split('/').next().unwrap_or(without_scheme);
    if host.is_empty() {
        trimmed.to_string()
    } else {
        host.to_string()
    }
}

impl BrowserCard {
    /// Create the card and start its browser worker. Chromium is discovered on
    /// the calling thread (a handful of `stat` calls) but launched on the
    /// worker, so a slow browser never freezes the UI. A discovery or spawn
    /// failure becomes an actionable `Unavailable` status instead of a panic.
    pub fn new(
        id: TerminalId,
        workspace_id: WorkspaceId,
        bounds: Bounds<Pixels>,
        canvas: WeakEntity<Canvas>,
        state: &BrowserState,
        cx: &mut Context<Self>,
    ) -> Self {
        let client = browser::resolve_client(&state.client);
        let url = browser::normalize_url(&state.url).unwrap_or_else(|_| "about:blank".to_string());
        let sandbox = std::env::var_os("AURI_CHROME_NO_SANDBOX").is_none();
        let profile = browser::profile_dir(
            &browser::cache_base(),
            workspace_id,
            id,
            profile_nonce(),
        );

        let mut status = BrowserStatus::Starting;
        let mut session = None;
        let mut events = None;
        match browser::discover_chrome() {
            Ok(chrome) => {
                match BrowserSession::spawn(client, url.clone(), chrome.path, sandbox, profile) {
                    Ok((spawned, receiver)) => {
                        session = Some(spawned);
                        events = Some(receiver);
                    }
                    Err(error) => {
                        status = BrowserStatus::Unavailable(format!(
                            "Não foi possível iniciar o navegador: {error}. Verifique o perfil e tente novamente."
                        ));
                    }
                }
            }
            Err(error) => {
                status = BrowserStatus::Unavailable(format!(
                    "Chromium não encontrado: {error}. Instale o Google Chrome ou o Chromium, ou defina AURI_CHROME com o caminho do executável."
                ));
            }
        }

        // Draining the channel off the render path is what turns worker frames
        // and failures into card state; the task ends with the entity.
        if let Some(receiver) = events {
            cx.spawn(async move |this, cx| {
                loop {
                    match receiver.recv().await {
                        Ok(event) => {
                            if this
                                .update(cx, |card, cx| card.apply_event(event, cx))
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(_) => {
                            // The worker ended without a specific failure
                            // (e.g. it was killed); never leave the card
                            // claiming to be starting forever, but keep a more
                            // precise error already reported by the worker.
                            let _ = this.update(cx, |card, cx| {
                                if matches!(card.status, BrowserStatus::Unavailable(_)) {
                                    return;
                                }
                                card.status = BrowserStatus::Unavailable(
                                    "o processo do navegador terminou".to_string(),
                                );
                                card.session = None;
                                cx.notify();
                            });
                            break;
                        }
                    }
                }
            })
            .detach();
        }

        Self {
            id,
            workspace_id,
            frame: CardFrame::new(
                bounds,
                1.0,
                0.0,
                0.0,
                MIN_BROWSER_WIDTH,
                MIN_BROWSER_HEIGHT,
            ),
            selected: false,
            connect_mode: false,
            connect_source: false,
            canvas,
            client,
            name: state.name.clone(),
            url: url.clone(),
            address_text: url,
            address_focused: false,
            address_error: None,
            snapshot: None,
            status,
            image: None,
            session,
            address: None,
            address_subscription: None,
        }
    }

    /// Test-only: a card whose browser could not start, with no worker and no
    /// discovery. The fixed error is supplied by the test helper.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn unavailable_for_test(
        id: TerminalId,
        workspace_id: WorkspaceId,
        bounds: Bounds<Pixels>,
        canvas: WeakEntity<Canvas>,
        client: &'static BrowserClient,
        name: String,
        url: String,
        error: String,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id,
            workspace_id,
            frame: CardFrame::new(
                bounds,
                1.0,
                0.0,
                0.0,
                MIN_BROWSER_WIDTH,
                MIN_BROWSER_HEIGHT,
            ),
            selected: false,
            connect_mode: false,
            connect_source: false,
            canvas,
            client,
            name,
            address_text: url.clone(),
            url,
            address_focused: false,
            address_error: None,
            snapshot: None,
            status: BrowserStatus::Unavailable(error),
            image: None,
            session: None,
            address: None,
            address_subscription: None,
        }
    }

    /// World-space bounds of the card.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.frame.bounds
    }

    /// Apply the canvas zoom/pan to this card.
    pub fn set_view(&mut self, zoom: f32, offset_x: f32, offset_y: f32, cx: &mut Context<Self>) {
        self.frame.set_view(zoom, offset_x, offset_y);
        cx.notify();
    }

    pub fn set_selected(&mut self, selected: bool, cx: &mut Context<Self>) {
        if self.selected != selected {
            self.selected = selected;
            cx.notify();
        }
    }

    /// Connection mode turns a press into edge completion and marks the source.
    pub fn set_connect_mode(&mut self, connecting: bool, source: bool, cx: &mut Context<Self>) {
        if self.connect_mode != connecting || self.connect_source != source {
            self.connect_mode = connecting;
            self.connect_source = source;
            cx.notify();
        }
    }

    /// Switch the emulated viewport. The worker keeps the last frame visible
    /// until Chromium repaints for the new client.
    pub fn set_client(&mut self, client: &'static BrowserClient, cx: &mut Context<Self>) {
        if self.client.id == client.id {
            return;
        }
        self.client = client;
        self.send_op(BrowserOp::Client(client));
        cx.notify();
    }

    /// Record a client switch that already ran over the session. Unlike
    /// [`Self::set_client`], this sends nothing; the host command applied the
    /// emulation and only needs the local field to match.
    pub fn confirm_client(&mut self, client: &'static BrowserClient, cx: &mut Context<Self>) {
        self.client = client;
        cx.notify();
    }

    /// The actionable reason the session is gone, including the worker's
    /// startup or teardown detail when it recorded one.
    fn unavailable_error(&self) -> String {
        match &self.status {
            BrowserStatus::Unavailable(detail) => format!("browser_unavailable: {detail}"),
            _ => "browser_unavailable: o navegador não está em execução".to_string(),
        }
    }

    /// Normalize and load a URL. Persisting it is the canvas' job.
    pub fn navigate(&mut self, url: String, cx: &mut Context<Self>) -> Result<(), String> {
        let normalized = browser::normalize_url(&url)?;
        self.url = normalized.clone();
        self.address_text = normalized.clone();
        let Some(session) = &self.session else {
            return Err(self.unavailable_error());
        };
        session.send(BrowserOp::Goto(normalized))?;
        self.address_error = None;
        cx.notify();
        Ok(())
    }

    /// Run one command and wait for its outcome; entry points that must not
    /// block the UI (header buttons, clicks) use `send_op` instead.
    pub fn command(&mut self, op: BrowserOp) -> Result<BrowserOutcome, String> {
        let Some(session) = &self.session else {
            return Err(self.unavailable_error());
        };
        session.command(op, BROWSER_COMMAND_TIMEOUT)
    }

    pub fn snapshot(&self) -> Option<&BrowserSnapshot> {
        self.snapshot.as_ref()
    }

    /// Release the current texture. Called when the card is removed.
    pub fn drop_texture(&mut self, cx: &mut App) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image, None);
        }
    }

    #[cfg(test)]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The emulated profile id currently shown by the card.
    pub fn client_id(&self) -> &'static str {
        self.client.id
    }

    #[cfg(test)]
    pub fn frame_image_for_test(&self) -> Option<Arc<RenderImage>> {
        self.image.clone()
    }

    /// Test-only: the live Chromium main PID, once the worker published it.
    #[cfg(test)]
    pub fn session_pid(&self) -> Option<u32> {
        self.session.as_ref().and_then(|session| session.pid())
    }

    /// Test-only diagnostic for live tests whose browser never paints.
    #[cfg(test)]
    pub fn status_for_test(&self) -> String {
        match &self.status {
            BrowserStatus::Starting => "starting".to_string(),
            BrowserStatus::Live => "live".to_string(),
            BrowserStatus::Unavailable(detail) => format!("unavailable: {detail}"),
        }
    }

    #[cfg(test)]
    pub fn set_frame_for_test(&mut self, image: Arc<RenderImage>) {
        self.image = Some(image);
    }

    #[cfg(test)]
    pub fn apply_frame_for_test(&mut self, image: Arc<RenderImage>, cx: &mut Context<Self>) {
        self.assign_frame(image, cx);
        cx.notify();
    }

    /// Apply one worker event. There is no `Window` here, so the address input
    /// is only synced from `render` (which has one) when it is not focused.
    fn apply_event(&mut self, event: BrowserEvent, cx: &mut Context<Self>) {
        match event {
            BrowserEvent::Frame(image) => {
                self.assign_frame(image, cx);
                cx.notify();
            }
            BrowserEvent::Snapshot(snapshot) => {
                self.url = snapshot.url.clone();
                self.address_text = snapshot.url.clone();
                self.status = BrowserStatus::Live;
                self.snapshot = Some(snapshot);
                cx.notify();
            }
            BrowserEvent::Unavailable(detail) => {
                self.status = BrowserStatus::Unavailable(detail);
                // Dropping the session ends the dead worker and its profile.
                self.session = None;
                // The status panel replaces the body; the last frame stays in
                // memory rather than being released during a paint.
                cx.notify();
            }
        }
    }

    /// Replace the visible frame, releasing the texture it displaced.
    fn assign_frame(&mut self, image: Arc<RenderImage>, cx: &mut App) {
        if let Some(previous) = std::mem::replace(&mut self.image, Some(image)) {
            cx.drop_image(previous, None);
        }
    }

    /// Run a toolbar navigation command. A rejected-address error describes the
    /// address field, not this navigation, so it must not linger after the
    /// user asks for Back, Reload or Stop.
    fn toolbar_op(&mut self, op: BrowserOp, cx: &mut Context<Self>) {
        self.address_error = None;
        self.send_op(op);
        cx.notify();
    }

    fn send_op(&mut self, op: BrowserOp) {
        if let Some(session) = &self.session {
            let _ = session.send(op);
        }
    }

    fn viewport(&self) -> (u32, u32) {
        self.snapshot
            .as_ref()
            .map(|snapshot| (snapshot.viewport_width, snapshot.viewport_height))
            .unwrap_or((self.client.width, self.client.height))
    }

    fn complete_connect(&self, cx: &mut App) {
        let canvas = self.canvas.clone();
        let id = self.id;
        let _ = canvas.update(cx, |canvas, cx| {
            canvas.complete_connect(ConnectionTarget::Card(id), cx)
        });
    }

    fn begin_drag(&mut self, mode: DragMode, position: Point<Pixels>) {
        self.frame.begin_drag(mode, position);
    }

    fn apply_drag(&mut self, event: &DragMoveEvent<DragToken>, entity_id: EntityId, cx: &mut App) {
        if !self.frame.apply_drag(event, entity_id, cx) {
            return;
        }
        let canvas = self.canvas.clone();
        cx.defer(move |cx| {
            let _ = canvas.update(cx, |_, cx| cx.notify());
        });
        if self.frame.notify_due() {
            cx.notify(entity_id);
        }
    }

    /// End a move/resize gesture; reports whether one was active so the
    /// matching mouse-up does not also count as a page click. `pub(crate)` so
    /// the canvas catch-all can end drags released over another card.
    pub(crate) fn end_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let active = self.frame.end_drag();
        if active {
            cx.notify();
        }
        active
    }

    /// Persist the live frame geometry after a move, resize or outside release.
    fn commit_bounds(&self, cx: &mut App) {
        let Some(canvas) = self.canvas.upgrade() else {
            return;
        };
        let workspace_id = self.workspace_id;
        let id = self.id;
        let bounds = crate::canvas::card_bounds(&self.frame.bounds);
        let _ = canvas.update(cx, |canvas, cx| {
            canvas.commit_card_bounds(workspace_id, id, bounds, cx)
        });
    }

    fn open_connect_menu(&self, position: Point<Pixels>, cx: &mut App) {
        let Some(canvas) = self.canvas.upgrade() else {
            return;
        };
        let workspace_id = self.workspace_id;
        let id = self.id;
        let _ = canvas.update(cx, |canvas, cx| {
            canvas.open_connect_menu(
                workspace_id,
                ConnectionTarget::Card(id),
                position,
                cx,
            )
        });
    }

    /// Screen-space body rectangle, excluding the header and address row.
    fn body_rect(&self) -> (f32, f32, f32, f32) {
        let (left, top, width, height) = self.frame.screen_rect();
        let inset = (TITLE_HEIGHT + BROWSER_ADDRESS_HEIGHT) * self.frame.zoom;
        (left, top + inset, width, (height - inset).max(1.0))
    }

    /// Create the address input on first render and wire its events.
    fn ensure_address(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(address) = &self.address {
            return address.clone();
        }
        let value = self.address_text.clone();
        let state = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(value)
                .placeholder("Endereço")
        });
        let workspace_id = self.workspace_id;
        let id = self.id;
        let subscription = cx.subscribe_in(
            &state,
            window,
            move |this, state, event: &InputEvent, _, cx| match event {
                InputEvent::Focus => this.address_focused = true,
                InputEvent::Blur => {
                    this.address_focused = false;
                    // The post-blur render resyncs the input from address_text.
                    cx.notify();
                }
                InputEvent::PressEnter { secondary: false } => {
                    let text = state.read(cx).value().to_string();
                    let url = match browser::normalize_url(&text) {
                        Ok(url) => url,
                        Err(error) => {
                            // Leave the typed text alone; the reason shows in
                            // the address row until a navigation starts.
                            this.address_error = Some(error);
                            cx.notify();
                            return;
                        }
                    };
                    match this.navigate(url.clone(), cx) {
                        Ok(()) => {
                            if let Some(canvas) = this.canvas.upgrade() {
                                let _ = canvas.update(cx, |canvas, cx| {
                                    canvas.persist_browser_url(workspace_id, id, url, cx)
                                });
                            }
                        }
                        Err(error) => {
                            this.address_error = Some(error);
                            cx.notify();
                        }
                    }
                }
                _ => {}
            },
        );
        self.address_subscription = Some(subscription);
        self.address = Some(state.clone());
        state
    }

    fn resize_handle(
        id: TerminalId,
        mode: DragMode,
        entity_id: EntityId,
        cx: &mut Context<Self>,
        connect_mode: bool,
        top_inset: f32,
    ) -> Stateful<Div> {
        resize_handle(
            cx,
            id,
            mode,
            entity_id,
            connect_mode,
            top_inset,
            move |this, position, _window, cx| {
                if this.connect_mode {
                    this.complete_connect(cx);
                    return;
                }
                this.begin_drag(mode, position);
            },
            move |this, event, entity_id, cx| this.apply_drag(event, entity_id, cx),
        )
    }
}

impl Render for BrowserCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.id;
        let workspace_id = self.workspace_id;
        let selected = self.selected;
        let connect_mode = self.connect_mode;
        let connect_source = self.connect_source;
        let zoom = self.frame.zoom;
        let entity_id = cx.entity_id();
        let title = if self.name.is_empty() {
            url_host(&self.url)
        } else {
            self.name.clone()
        };
        let client_id = self.client.id;
        let client_label = self.client.label;
        let address = self.ensure_address(window, cx);

        // The input is the only writer while the user is typing; otherwise the
        // page's URL (snapshot or Enter) wins.
        if !self.address_focused {
            let text = self.address_text.clone();
            if address.read(cx).value().as_str() != text {
                address.update(cx, |state, cx| state.set_value(text, window, cx));
            }
        }

        let body_content: AnyElement = if let BrowserStatus::Unavailable(error) = &self.status {
            let error = error.clone();
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .px(px(SPACE_PANEL * zoom))
                .child(
                    div()
                        .debug_selector(|| "browser-unavailable".to_string())
                        .text_color(rgb(COLOR_DANGER))
                        .child("Navegador indisponível"),
                )
                .child(
                    div()
                        .text_center()
                        .text_size(px(FONT_CARD_PATH * zoom))
                        .text_color(rgb(COLOR_MUTED))
                        .child(error),
                )
                .into_any_element()
        } else if let Some(image) = self.image.clone() {
            img(ImageSource::Render(image))
                .id(("browser-frame", id))
                .debug_selector(|| "browser-frame".to_string())
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .child(
                    div()
                        .debug_selector(|| "browser-starting".to_string())
                        .text_color(rgb(COLOR_MUTED))
                        .child("Iniciando o navegador…"),
                )
                .child(
                    div()
                        .text_size(px(FONT_CARD_PATH * zoom))
                        .text_color(rgb(COLOR_SUBTLE))
                        .child("A primeira página pode levar alguns segundos."),
                )
                .into_any_element()
        };

        let body_inset = (TITLE_HEIGHT + BROWSER_ADDRESS_HEIGHT) * zoom;
        let card_weak = cx.weak_entity();
        let menu_canvas = self.canvas.clone();
        let title_workspace = workspace_id;
        let title_card = id;
        let nav_canvas = self.canvas.clone();

        div()
            .id(("browser-card", id))
            .debug_selector(|| "browser-card".to_string())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.connect_mode {
                        this.complete_connect(cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_connect_menu(event.position, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                    let dragged = this.end_drag(cx);
                    this.commit_bounds(cx);
                    if dragged {
                        return;
                    }
                    if this.connect_mode || !matches!(this.status, BrowserStatus::Live) {
                        return;
                    }
                    let body = this.body_rect();
                    let viewport = this.viewport();
                    let point = (f32::from(event.position.x), f32::from(event.position.y));
                    if let Some((x, y)) = browser::fit_click(body, viewport, point) {
                        this.send_op(BrowserOp::Click { x, y });
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.end_drag(cx);
                    this.commit_bounds(cx);
                }),
            )
            .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                cx.stop_propagation();
                if !matches!(this.status, BrowserStatus::Live) {
                    return;
                }
                let body = this.body_rect();
                let viewport = this.viewport();
                let point = (f32::from(event.position.x), f32::from(event.position.y));
                let Some((x, y)) = browser::fit_click(body, viewport, point) else {
                    return;
                };
                let (dx, dy) = crate::card::scroll_delta(event);
                let clamp = |value: f32| {
                    f64::from(value).clamp(-BROWSER_SCROLL_LIMIT, BROWSER_SCROLL_LIMIT)
                };
                this.send_op(BrowserOp::Scroll {
                    x: Some(x),
                    y: Some(y),
                    dx: clamp(dx),
                    dy: clamp(dy),
                });
            }))
            .absolute()
            .left(px(self.frame.screen_rect().0))
            .top(px(self.frame.screen_rect().1))
            .w(px(self.frame.screen_rect().2))
            .h(px(self.frame.screen_rect().3))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(RADIUS_CONTROL * zoom))
            .bg(rgb(COLOR_BASE))
            .text_size(px(FONT_CARD_TITLE * zoom))
            .text_color(rgb(COLOR_FOREGROUND))
            .when(selected, |card| {
                card.border_2().border_dashed().border_color(rgb(COLOR_SELECTION))
            })
            .when(!selected, |card| {
                card.border_1().border_color(rgb(COLOR_BORDER))
            })
            .when(connect_source, |card| {
                card.border_2().border_color(rgb(CONNECTION_SOURCE_COLOR))
            })
            .when(connect_mode, |card| card.cursor(CursorStyle::Crosshair))
            .child(
                div()
                    .id(("browser-header", id))
                    .debug_selector(|| "browser-header".to_string())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(px(TITLE_HEIGHT * zoom))
                    .px(px(SPACE_NORMAL * zoom))
                    .gap(px(SPACE_TIGHT * zoom))
                    .bg(rgb(COLOR_ELEVATED))
                    .child(
                        div()
                            .id(("browser-title", id))
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_NORMAL * zoom))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    if this.connect_mode {
                                        this.complete_connect(cx);
                                        return;
                                    }
                                    let _ = this.canvas.upgrade().map(|canvas| {
                                        canvas.update(cx, |canvas, cx| {
                                            canvas.select(title_workspace, title_card, cx)
                                        })
                                    });
                                    this.begin_drag(DragMode::Move, event.position);
                                }),
                            )
                            .on_drag(DragToken::new(DragMode::Move, entity_id), |token, _, _, cx| {
                                cx.new(|_| *token)
                            })
                            .on_drag_move(cx.listener(
                                move |this, event: &DragMoveEvent<DragToken>, _, cx| {
                                    this.apply_drag(event, entity_id, cx);
                                },
                            ))
                            .child(
                                svg()
                                    .path("globe.svg")
                                    .w(px(ICON_SIZE * zoom))
                                    .h(px(ICON_SIZE * zoom))
                                    .text_color(rgb(COLOR_MUTED)),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "browser-title".to_string())
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(SPACE_TIGHT))
                            .child(
                                div()
                                    .debug_selector(|| "browser-client".to_string())
                                    .child(
                                        DropdownButton::new(("browser-client", id))
                                            .compact()
                                            .with_variant(ButtonVariant::Ghost)
                                            .button(
                                                Button::new(("browser-client-button", id))
                                                    .label(client_label)
                                                    .compact()
                                                    .with_variant(ButtonVariant::Ghost),
                                            )
                                            .dropdown_menu(move |menu: PopupMenu, _, _| {
                                                let mut menu = menu;
                                                for client in &browser::BROWSER_CLIENTS {
                                                    let client: &'static BrowserClient = client;
                                                    let card = card_weak.clone();
                                                    let canvas = menu_canvas.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(client.label)
                                                            .checked(client.id == client_id)
                                                            .on_click(move |_, _, app| {
                                                                let _ = card.update(
                                                                    app,
                                                                    |this, cx| {
                                                                        this.set_client(client, cx)
                                                                    },
                                                                );
                                                                let _ = canvas.update(
                                                                    app,
                                                                    |canvas, cx| {
                                                                        canvas.persist_browser_client(
                                                                            workspace_id,
                                                                            id,
                                                                            client.id,
                                                                            cx,
                                                                        )
                                                                    },
                                                                );
                                                            }),
                                                    );
                                                }
                                                menu
                                            }),
                                    ),
                            )
                            .child(
                                Button::new(("browser-back", id))
                                    .label("◀")
                                    .tooltip("Voltar")
                                    .compact()
                                    .with_variant(ButtonVariant::Ghost)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toolbar_op(BrowserOp::Back, cx)
                                    })),
                            )
                            .child(
                                Button::new(("browser-reload", id))
                                    .label("⟲")
                                    .tooltip("Recarregar")
                                    .compact()
                                    .with_variant(ButtonVariant::Ghost)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toolbar_op(BrowserOp::Reload, cx)
                                    })),
                            )
                            .child(
                                Button::new(("browser-stop", id))
                                    .label("■")
                                    .tooltip("Parar")
                                    .compact()
                                    .with_variant(ButtonVariant::Ghost)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toolbar_op(BrowserOp::Stop, cx)
                                    })),
                            )
                            .child(
                                Button::new(("browser-close", id))
                                    .label("×")
                                    .tooltip("Fechar")
                                    .compact()
                                    .with_variant(ButtonVariant::Ghost)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.connect_mode {
                                            return;
                                        }
                                        let canvas = nav_canvas.clone();
                                        let _ = canvas.update(cx, |canvas, cx| {
                                            canvas.remove(workspace_id, id, cx)
                                        });
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id(("browser-address", id))
                    .debug_selector(|| "browser-address".to_string())
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(BROWSER_ADDRESS_HEIGHT * zoom))
                    .px(px(SPACE_NORMAL * zoom))
                    .bg(rgb(COLOR_PANEL))
                    .child(
                        Input::new(&address)
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false)
                            .text_size(px(FONT_CARD_PATH * zoom))
                            .text_color(rgb(COLOR_FOREGROUND))
                            .h_full()
                            .flex_1(),
                    )
                    .when_some(self.address_error.clone(), |row, error| {
                        row.child(
                            div()
                                .flex_none()
                                .max_w(px(220.0 * zoom))
                                .overflow_hidden()
                                .text_size(px(FONT_CARD_PATH * zoom))
                                .text_color(rgb(COLOR_DANGER))
                                .child(error),
                        )
                    }),
            )
            .child(
                div()
                    .id(("browser-body", id))
                    .debug_selector(|| "browser-body".to_string())
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .bg(rgb(COLOR_BASE))
                    .when(connect_mode, |body| body.cursor(CursorStyle::Crosshair))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if this.connect_mode {
                                this.complete_connect(cx);
                            } else if let Some(canvas) = this.canvas.upgrade() {
                                let _ = canvas.update(cx, |canvas, cx| {
                                    canvas.select(workspace_id, id, cx)
                                });
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(body_content),
            )
            .child(Self::resize_handle(
                id,
                DragMode::ResizeLeft,
                entity_id,
                cx,
                connect_mode,
                body_inset,
            ))
            .child(Self::resize_handle(
                id,
                DragMode::ResizeRight,
                entity_id,
                cx,
                connect_mode,
                body_inset,
            ))
            .child(Self::resize_handle(
                id,
                DragMode::ResizeTop,
                entity_id,
                cx,
                connect_mode,
                body_inset,
            ))
            .child(Self::resize_handle(
                id,
                DragMode::ResizeBottom,
                entity_id,
                cx,
                connect_mode,
                body_inset,
            ))
            .child(Self::resize_handle(
                id,
                DragMode::ResizeTopLeft,
                entity_id,
                cx,
                connect_mode,
                body_inset,
            ))
            .child(Self::resize_handle(
                id,
                DragMode::ResizeTopRight,
                entity_id,
                cx,
                connect_mode,
                body_inset,
            ))
            .child(Self::resize_handle(
                id,
                DragMode::ResizeBottomLeft,
                entity_id,
                cx,
                connect_mode,
                body_inset,
            ))
            .child(Self::resize_handle(
                id,
                DragMode::ResizeBottomRight,
                entity_id,
                cx,
                connect_mode,
                body_inset,
            ))
    }
}
