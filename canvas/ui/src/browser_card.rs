//! A canvas card showing one headless Chromium as a live screencast.
//!
//! The UI thread never launches or talks to Chromium: [`BrowserSession::spawn`]
//! owns a worker thread, and [`BrowserCard::new`] returns immediately. Frames
//! arrive on their own latest-wins channel, snapshots and failures on another,
//! each drained by a GPUI task.
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use auro::gpui::{
    AnyElement, App, Bounds, Context, Corner, CursorStyle, Div, DragMoveEvent, Entity, EntityId,
    ImageSource, MouseButton, MouseDownEvent, MouseUpEvent, ObjectFit, Pixels, Point, Render,
    RenderImage, ScrollWheelEvent, Stateful, Subscription, WeakEntity, Window, div, img, px, rgb,
    svg,
};
use auro::prelude::*;
use canvas_types::{BrowserState, BrowserTabState, ConnectionTarget, TerminalId, WorkspaceId};
use gpui_component::Icon;
use gpui_component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};

use crate::browser::{self, BrowserClient};
use crate::browser_session::{
    BrowserEvent, BrowserOp, BrowserOutcome, BrowserSession, BrowserSnapshot, BrowserStreams,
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
    /// Every open page. Only the active tab's page is live in the one
    /// Chromium this card owns; switching a tab navigates to that page.
    tabs: Vec<BrowserTabState>,
    active_tab: usize,
    /// Last page viewport (world/CSS px) and JPEG capture (physical screen px)
    /// sent to the worker. The page lays out at the card's real window size;
    /// the capture is only the pixels the card actually shows.
    last_viewport: Option<(u32, u32)>,
    last_frame_size: Option<(u32, u32)>,
    /// Test-only proof that the whole client chip opened its menu. The old
    /// split button made only the caret work; this flag is set by the menu
    /// builder, not by the render.
    #[cfg(test)]
    client_menu_built: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    human_click_probe: std::sync::Arc<std::sync::Mutex<Option<(f64, f64)>>>,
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

/// Human-facing address errors. The normalization and session layers use
/// terse internal codes; the omnibox must say what the person can do next.
fn address_error_text(error: &str) -> String {
    if error.starts_with("url scheme") {
        "Esse tipo de endereço não é permitido".to_string()
    } else if error == "url is empty" {
        "Digite um endereço ou uma pesquisa".to_string()
    } else if error.starts_with("browser_timeout") {
        "O navegador não respondeu".to_string()
    } else if error.starts_with("browser_unavailable") {
        "O navegador não está disponível".to_string()
    } else {
        error.to_string()
    }
}

/// Host part of a URL, which is what a tab has room to show.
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
        // Configs saved before tabs existed have only `url`; adopt it as the
        // first tab. Normalize every tab so a malformed saved page cannot
        // abort the card during restore.
        let mut tabs = state.tabs.clone();
        if tabs.is_empty() {
            tabs.push(BrowserTabState {
                url: state.url.clone(),
                title: String::new(),
            });
        }
        for tab in &mut tabs {
            tab.url =
                browser::normalize_url(&tab.url).unwrap_or_else(|_| "about:blank".to_string());
        }
        let active_tab = state.active_tab.min(tabs.len().saturating_sub(1));
        let url = tabs
            .get(active_tab)
            .map(|tab| tab.url.clone())
            .unwrap_or_else(|| "about:blank".to_string());
        let sandbox = std::env::var_os("AURI_CHROME_NO_SANDBOX").is_none();
        let profile =
            browser::profile_dir(&browser::cache_base(), workspace_id, id, profile_nonce());

        let mut status = BrowserStatus::Starting;
        let mut session = None;
        let mut streams = None;
        match browser::discover_chrome() {
            Ok(chrome) => {
                match BrowserSession::spawn(client, url.clone(), chrome.path, sandbox, profile) {
                    Ok((spawned, spawned_streams)) => {
                        session = Some(spawned);
                        streams = Some(spawned_streams);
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

        // Frames and control events have their own tasks: a slow snapshot must
        // never delay the page, and a burst of frames must never crowd out an
        // address-bar update or a failure. Both tasks end with the entity.
        if let Some(BrowserStreams { frames, events }) = streams {
            cx.spawn(async move |this, cx| {
                while let Ok(image) = frames.recv().await {
                    if this
                        .update(cx, |card, cx| {
                            card.assign_frame(image, cx);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();

            cx.spawn(async move |this, cx| {
                loop {
                    match events.recv().await {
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
            frame: CardFrame::new(bounds, 1.0, 0.0, 0.0, MIN_BROWSER_WIDTH, MIN_BROWSER_HEIGHT),
            selected: false,
            connect_mode: false,
            connect_source: false,
            canvas,
            client,
            name: state.name.clone(),
            tabs,
            active_tab,
            last_viewport: None,
            last_frame_size: None,
            #[cfg(test)]
            client_menu_built: Default::default(),
            #[cfg(test)]
            human_click_probe: Default::default(),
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
            frame: CardFrame::new(bounds, 1.0, 0.0, 0.0, MIN_BROWSER_WIDTH, MIN_BROWSER_HEIGHT),
            selected: false,
            connect_mode: false,
            connect_source: false,
            canvas,
            client,
            name,
            tabs: vec![BrowserTabState {
                url: url.clone(),
                title: String::new(),
            }],
            active_tab: 0,
            last_viewport: None,
            last_frame_size: None,
            #[cfg(test)]
            client_menu_built: Default::default(),
            #[cfg(test)]
            human_click_probe: Default::default(),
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
        // A card whose Chromium never started must keep its actionable error;
        // switching the profile cannot strand it on "Carregando…" forever.
        if self.session.is_some() {
            self.status = BrowserStatus::Starting;
        }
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

    /// Normalize and load a URL in the active tab. The tab strip, the stored
    /// active URL and the live session all move together.
    pub fn navigate(&mut self, url: String, cx: &mut Context<Self>) -> Result<(), String> {
        let normalized = browser::normalize_url(&url)?;
        let Some(session) = &self.session else {
            return Err(self.unavailable_error());
        };
        self.url = normalized.clone();
        self.address_text = normalized.clone();
        self.address_error = None;
        self.status = BrowserStatus::Starting;
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.url = normalized.clone();
        }
        session.send(BrowserOp::Goto(normalized))?;
        // Persistence belongs to the caller. The CLI path invokes this from
        // inside Canvas::update; calling back into the canvas here would
        // re-enter the entity and panic ("already being updated").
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

    /// What a tab shows: the page title once the snapshot has one, then the
    /// host, then the new-tab label. A tab is never blank.
    fn tab_title(&self, index: usize) -> String {
        let Some(tab) = self.tabs.get(index) else {
            return "Nova guia".to_string();
        };
        if !tab.title.trim().is_empty() {
            return tab.title.clone();
        }
        if tab.url.is_empty() || tab.url == "about:blank" {
            "Nova guia".to_string()
        } else {
            url_host(&tab.url)
        }
    }

    fn sync_active_tab(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if !self.url.is_empty() {
            tab.url = self.url.clone();
        }
        if let Some(snapshot) = &self.snapshot
            && !snapshot.title.trim().is_empty()
        {
            tab.title = snapshot.title.clone();
        }
    }

    /// Persist tabs as one edit; the canvas mirrors the active URL into the
    /// stored `BrowserState.url`, which is what the CLI verbs target.
    fn persist_tabs(&self, cx: &mut App) {
        let Some(canvas) = self.canvas.upgrade() else {
            return;
        };
        let tabs = self.tabs.clone();
        let active_tab = self.active_tab;
        let workspace = self.workspace_id;
        let id = self.id;
        let _ = canvas.update(cx, |canvas, cx| {
            canvas.persist_browser_tabs(workspace, id, tabs, active_tab, cx)
        });
    }

    /// Make the active tab the live page. The screencast is one Chromium, so
    /// the old texture is released and the browser navigates to the tab URL.
    fn load_active_page(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let url = tab.url.clone();
        self.url = url.clone();
        self.address_text = url.clone();
        self.address_error = None;
        self.snapshot = None;
        if let Some(image) = self.image.take() {
            cx.drop_image(image, None);
        }
        if self.session.is_some() {
            self.status = BrowserStatus::Starting;
            self.send_op(BrowserOp::Goto(url));
        }
        self.persist_tabs(cx);
        cx.notify();
    }

    fn select_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() || index == self.active_tab {
            return;
        }
        self.sync_active_tab();
        self.active_tab = index;
        self.load_active_page(cx);
    }

    fn new_tab(&mut self, cx: &mut Context<Self>) {
        let url = "https://www.google.com/".to_string();
        self.tabs.push(BrowserTabState {
            url: url.clone(),
            title: "Nova guia".to_string(),
        });
        self.active_tab = self.tabs.len() - 1;
        self.load_active_page(cx);
    }

    fn set_address_value(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(address) = self.address.clone() {
            address.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }

    /// Focus the omnibox empty, not pre-filled with the new tab's Google URL.
    /// Chrome's new-tab field is empty; appending after the URL would turn
    /// "gatos" into `google.com/gatos` instead of a search.
    fn focus_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_address_value(String::new(), window, cx);
        if let Some(address) = self.address.clone() {
            address.update(cx, |state, cx| state.focus(window, cx));
        }
    }

    /// Close one page, or the whole card when it was the last page. Closing an
    /// inactive tab never disturbs the live page; closing the active one
    /// activates its successor.
    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            self.close_card(cx);
            return;
        }
        let was_active = index == self.active_tab;
        if !was_active {
            self.sync_active_tab();
        }
        self.tabs.remove(index);
        if index < self.active_tab {
            self.active_tab -= 1;
        }
        if was_active {
            self.active_tab = self.active_tab.min(self.tabs.len() - 1);
            self.load_active_page(cx);
        } else {
            self.persist_tabs(cx);
            cx.notify();
        }
    }

    fn close_card(&self, cx: &mut App) {
        let Some(canvas) = self.canvas.upgrade() else {
            return;
        };
        let workspace = self.workspace_id;
        let id = self.id;
        let _ = canvas.update(cx, |canvas, cx| canvas.remove(workspace, id, cx));
    }

    fn is_loading(&self) -> bool {
        self.session.is_some()
            && (matches!(self.status, BrowserStatus::Starting)
                || self
                    .snapshot
                    .as_ref()
                    .is_none_or(|snapshot| !snapshot.ready))
    }

    #[cfg(test)]
    pub fn client_menu_built_for_test(&self) -> bool {
        self.client_menu_built
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn human_click_for_test(&self) -> Option<(f64, f64)> {
        *self.human_click_probe.lock().unwrap()
    }

    #[cfg(test)]
    pub fn new_tab_clears_address_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Focus is omitted: the test window is not a gpui-component Root, so
        // InputState::focus panics there. Production calls focus_new_tab and
        // its Focus event sets this flag; here we set it directly so render
        // does not resync the field from the tab URL.
        self.new_tab(cx);
        self.address_focused = true;
        self.set_address_value(String::new(), window, cx);
    }

    #[cfg(test)]
    pub fn address_value_for_test(&self, cx: &App) -> String {
        self.address
            .as_ref()
            .map(|address| address.read(cx).value().to_string())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn tabs_for_test(&self) -> Vec<(String, String)> {
        self.tabs
            .iter()
            .map(|tab| (tab.url.clone(), tab.title.clone()))
            .collect()
    }

    #[cfg(test)]
    pub fn active_tab_for_test(&self) -> usize {
        self.active_tab
    }

    #[cfg(test)]
    pub fn select_tab_for_test(&mut self, index: usize, cx: &mut Context<Self>) {
        self.select_tab(index, cx);
    }

    #[cfg(test)]
    pub fn new_tab_for_test(&mut self, cx: &mut Context<Self>) {
        self.new_tab(cx);
    }

    #[cfg(test)]
    pub fn close_tab_for_test(&mut self, index: usize, cx: &mut Context<Self>) {
        self.close_tab(index, cx);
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
            BrowserEvent::Snapshot(snapshot) => {
                self.url = snapshot.url.clone();
                if !self.address_focused {
                    self.address_text = snapshot.url.clone();
                }
                let tabs_changed = if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    let previous = (tab.url.clone(), tab.title.clone());
                    tab.url = snapshot.url.clone();
                    if snapshot.title.trim().is_empty() {
                        // `about:blank` and pages without a title must not
                        // keep the previous document's label.
                        tab.title.clear();
                    } else {
                        tab.title = snapshot.title.clone();
                    }
                    (tab.url.clone(), tab.title.clone()) != previous
                } else {
                    false
                };
                if tabs_changed {
                    self.persist_tabs(cx);
                }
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

    /// Keep both the page layout and the JPEG capture at the card's page
    /// rectangle. The viewport is in world/CSS pixels; the capture is the
    /// physical screen size. This is what a real browser does with its window:
    /// a 620px card lays out Google at 620px instead of scaling a 1440px page.
    /// A 24px deadband avoids churn while the user drags the card.
    fn sync_frame_size(&mut self) {
        if self.session.is_none() {
            return;
        }
        let zoom = self.frame.zoom;
        let (_, _, screen_width, screen_height) = self.frame.screen_rect();
        let body_world = (
            f32::from(self.frame.bounds.size.width).round().max(1.0) as u32,
            (f32::from(self.frame.bounds.size.height) - CHROME_HEIGHT)
                .round()
                .max(1.0) as u32,
        );
        let body_screen = (
            screen_width.round().max(1.0) as u32,
            (screen_height - CHROME_HEIGHT * zoom)
                .round()
                .max(1.0) as u32,
        );
        let changed = |last: Option<(u32, u32)>, size: (u32, u32)| {
            last.is_none_or(|last| last.0.abs_diff(size.0) >= 24 || last.1.abs_diff(size.1) >= 24)
        };
        if changed(self.last_viewport, body_world) {
            self.last_viewport = Some(body_world);
            self.send_op(BrowserOp::Viewport {
                width: body_world.0,
                height: body_world.1,
            });
        }
        if changed(self.last_frame_size, body_screen) {
            self.last_frame_size = Some(body_screen);
            self.send_op(BrowserOp::FrameSize {
                width: body_screen.0,
                height: body_screen.1,
            });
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
            canvas.open_connect_menu(workspace_id, ConnectionTarget::Card(id), position, cx)
        });
    }

    /// Window-space body rectangle, excluding the Chrome tab strip and
    /// toolbar. `CardFrame::screen_rect` is relative to the canvas stage, so
    /// the drawer/stage origin must be added before comparing it with a
    /// pointer event.
    fn body_rect(&self, cx: &App) -> (f32, f32, f32, f32) {
        let (left, top, width, height) = self.frame.screen_rect();
        let stage_left = self
            .canvas
            .upgrade()
            .map(|canvas| canvas.read(cx).stage_left(cx))
            .unwrap_or(0.0);
        let inset = CHROME_HEIGHT * self.frame.zoom;
        (
            stage_left + left,
            top + inset,
            width,
            (height - inset).max(1.0),
        )
    }

    /// Create the address input on first render and wire its events.
    fn ensure_address(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(address) = &self.address {
            return address.clone();
        }
        let value = self.address_text.clone();
        let state = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(value)
                .placeholder("Pesquise no Google ou digite um URL")
        });
        let subscription = cx.subscribe_in(
            &state,
            window,
            move |this, state, event: &InputEvent, _, cx| match event {
                InputEvent::Focus => {
                    this.address_focused = true;
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.address_focused = false;
                    // The post-blur render resyncs the input from address_text.
                    cx.notify();
                }
                InputEvent::Change => {
                    if this.address_error.is_some() {
                        this.address_error = None;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { secondary: false } => {
                    let text = state.read(cx).value().to_string();
                    let url = match browser::omnibox_target(&text) {
                        Ok(url) => url,
                        Err(error) => {
                            // Leave the typed text alone; the reason shows in
                            // the address row until a navigation starts.
                            this.address_error = Some(address_error_text(&error));
                            cx.notify();
                            return;
                        }
                    };
                    match this.navigate(url, cx) {
                        Ok(()) => this.persist_tabs(cx),
                        Err(error) => {
                            this.address_error = Some(address_error_text(&error));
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
        // At the card's minimum width the three nav buttons and a labelled
        // profile chip would leave no room for the address. The profile label
        // is the least essential text, so it collapses to its device icon.
        let narrow = self.frame.screen_rect().2 < 430.0;
        let nav_size = CHROME_NAV_BUTTON * zoom;
        let client_id = self.client.id;
        let client_label = self.client.label;
        let client_icon = if self.client.mobile {
            "chrome-phone.svg"
        } else {
            "chrome-monitor.svg"
        };
        let loading = self.is_loading();
        let address_focused = self.address_focused;
        let address_error = self.address_error.clone();
        let is_https = self.url.starts_with("https://");
        let active_tab = self.active_tab;
        let tab_titles: Vec<String> = (0..self.tabs.len())
            .map(|index| self.tab_title(index))
            .collect();
        let address = self.ensure_address(window, cx);

        // The input is the only writer while the user is typing; otherwise the
        // page's URL (snapshot or Enter) wins.
        if !self.address_focused {
            let text = self.address_text.clone();
            if address.read(cx).value().as_str() != text {
                address.update(cx, |state, cx| state.set_value(text, window, cx));
            }
        }
        self.sync_frame_size();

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
                .gap(px(SPACE_NORMAL * zoom))
                .px(px(SPACE_PANEL * zoom))
                .bg(rgb(CHROME_PAGE_BG))
                .child(
                    svg()
                        .path("globe.svg")
                        .w(px(40.0 * zoom))
                        .h(px(40.0 * zoom))
                        .text_color(rgb(CHROME_PAGE_MUTED)),
                )
                .child(
                    div()
                        .debug_selector(|| "browser-unavailable".to_string())
                        .text_size(px(14.0 * zoom))
                        .text_color(rgb(CHROME_PAGE_TEXT))
                        .child("Não foi possível abrir o navegador"),
                )
                .child(
                    div()
                        .max_w(px(440.0 * zoom))
                        .text_center()
                        .text_size(px(FONT_CARD_PATH * zoom))
                        .text_color(rgb(CHROME_PAGE_MUTED))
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
                .bg(rgb(CHROME_PAGE_BG))
                .child(
                    div()
                        .debug_selector(|| "browser-starting".to_string())
                        .text_size(px(13.0 * zoom))
                        .text_color(rgb(CHROME_PAGE_MUTED))
                        .child("Carregando…"),
                )
                .child(
                    div()
                        .text_size(px(FONT_CARD_PATH * zoom))
                        .text_color(rgb(CHROME_PAGE_MUTED))
                        .child("A primeira página pode levar alguns segundos."),
                )
                .into_any_element()
        };

        let body_inset = CHROME_HEIGHT * zoom;
        let card_weak = cx.weak_entity();
        let menu_canvas = self.canvas.clone();
        let mut tab_elements: Vec<AnyElement> = Vec::with_capacity(tab_titles.len());

        for (index, title) in tab_titles.into_iter().enumerate() {
            let is_active = index == active_tab;
            let tab_key = id.wrapping_mul(64).wrapping_add(index as u64);
            let select_canvas = self.canvas.clone();
            let tab = div()
                .id(("browser-tab", tab_key))
                .debug_selector(|| "browser-tab".to_string())
                .flex()
                .flex_1()
                .min_w(px(CHROME_TAB_MIN_WIDTH * zoom))
                .max_w(px(CHROME_TAB_MAX_WIDTH * zoom))
                .h(px(CHROME_TAB_HEIGHT * zoom))
                .items_center()
                .gap(px(6.0 * zoom))
                .px(px(8.0 * zoom))
                .rounded_tl(px(CHROME_TAB_RADIUS * zoom))
                .rounded_tr(px(CHROME_TAB_RADIUS * zoom))
                .bg(rgb(if is_active {
                    CHROME_TAB_ACTIVE_BG
                } else {
                    CHROME_TAB_INACTIVE_BG
                }))
                .hover(|style| style.bg(rgb(CHROME_TAB_HOVER_BG)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.connect_mode {
                            this.complete_connect(cx);
                            return;
                        }
                        let _ = select_canvas.upgrade().map(|canvas| {
                            canvas.update(cx, |canvas, cx| canvas.select(workspace_id, id, cx))
                        });
                        this.select_tab(index, cx);
                    }),
                )
                .child(
                    svg()
                        .path("globe.svg")
                        .w(px(14.0 * zoom))
                        .h(px(14.0 * zoom))
                        .text_color(rgb(if is_active {
                            CHROME_TEXT_DIM
                        } else {
                            CHROME_TEXT_MUTED
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5 * zoom))
                        .text_color(rgb(if is_active {
                            CHROME_TEXT
                        } else {
                            CHROME_TEXT_MUTED
                        }))
                        .when(is_active, |title| {
                            title.debug_selector(|| "browser-title".to_string())
                        })
                        .child(title),
                )
                .child(
                    div()
                        .id(("browser-tab-close", tab_key))
                        .flex_none()
                        .w(px(CHROME_CLOSE_SIZE * zoom))
                        .h(px(CHROME_CLOSE_SIZE * zoom))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(3.0 * zoom))
                        .hover(|style| style.bg(rgb(CHROME_TAB_HOVER_BG)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_, _, _, cx| cx.stop_propagation()),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_tab(index, cx);
                            }),
                        )
                        .child(
                            svg()
                                .path("x.svg")
                                .w(px(11.0 * zoom))
                                .h(px(11.0 * zoom))
                                .text_color(rgb(CHROME_TEXT_MUTED)),
                        ),
                );
            tab_elements.push(tab.into_any_element());
        }

        let new_tab_button = div()
            .id(("browser-new-tab", id))
            .debug_selector(|| "browser-new-tab".to_string())
            .flex_none()
            .w(px(28.0 * zoom))
            .h(px(CHROME_TAB_HEIGHT * zoom))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0 * zoom))
            .hover(|style| style.bg(rgb(CHROME_TAB_HOVER_BG)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if this.connect_mode {
                        return;
                    }
                    this.new_tab(cx);
                    this.focus_new_tab(window, cx);
                }),
            )
            .child(
                svg()
                    .path("plus.svg")
                    .w(px(16.0 * zoom))
                    .h(px(16.0 * zoom))
                    .text_color(rgb(CHROME_TEXT_MUTED)),
            );

        let close_label = if self.name.is_empty() {
            "Fechar".to_string()
        } else {
            format!("Fechar {}", self.name)
        };
        let window_close = div()
            .id(("browser-close", id))
            .debug_selector(|| "browser-close".to_string())
            .flex_none()
            .w(px(28.0 * zoom))
            .h(px(CHROME_TAB_HEIGHT * zoom))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(
                Button::new(("browser-close-button", id))
                    .icon(Icon::default().path("x.svg"))
                    .tooltip(close_label)
                    .compact()
                    .with_variant(ButtonVariant::Ghost)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.connect_mode {
                            return;
                        }
                        this.close_card(cx);
                    })),
            );

        let tab_strip = div()
            .id(("browser-tabs", id))
            .debug_selector(|| "browser-tabs".to_string())
            .flex()
            .flex_none()
            .items_end()
            .h(px(CHROME_TAB_STRIP_HEIGHT * zoom))
            .px(px(6.0 * zoom))
            .pt(px(6.0 * zoom))
            .bg(rgb(CHROME_TAB_STRIP_BG))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if this.connect_mode {
                        this.complete_connect(cx);
                        return;
                    }
                    let _ = this.canvas.upgrade().map(|canvas| {
                        canvas.update(cx, |canvas, cx| canvas.select(workspace_id, id, cx))
                    });
                    this.begin_drag(DragMode::Move, event.position);
                }),
            )
            .on_drag(
                DragToken::new(DragMode::Move, entity_id),
                |token, _, _, cx| cx.new(|_| *token),
            )
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<DragToken>, _, cx| {
                    this.apply_drag(event, entity_id, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.end_drag(cx);
                    this.commit_bounds(cx);
                    cx.stop_propagation();
                }),
            )
            .when(connect_mode, |strip| strip.cursor(CursorStyle::Crosshair))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(CHROME_TAB_HEIGHT * zoom))
                    .items_center()
                    .gap(px(2.0 * zoom))
                    .overflow_hidden()
                    .children(tab_elements),
            )
            // The plus sits outside the clipped tab row so it stays reachable
            // at the 240 px minimum and when several tabs overflow.
            .child(new_tab_button)
            .child(window_close);

        let back = Button::new(("browser-back", id))
            .icon(Icon::default().path("chrome-back.svg"))
            .tooltip("Voltar")
            .compact()
            .with_variant(ButtonVariant::Ghost)
            .w(px(nav_size))
            .h(px(nav_size))
            .p(px(0.0))
            .on_click(cx.listener(|this, _, _, cx| this.toolbar_op(BrowserOp::Back, cx)));
        let forward = Button::new(("browser-forward", id))
            .icon(Icon::default().path("chrome-forward.svg"))
            .tooltip("Avançar")
            .compact()
            .with_variant(ButtonVariant::Ghost)
            .w(px(nav_size))
            .h(px(nav_size))
            .p(px(0.0))
            .on_click(cx.listener(|this, _, _, cx| this.toolbar_op(BrowserOp::Forward, cx)));
        let reload = Button::new(("browser-reload", id))
            .icon(Icon::default().path(if loading {
                "chrome-stop.svg"
            } else {
                "chrome-reload.svg"
            }))
            .tooltip(if loading { "Parar" } else { "Recarregar" })
            .compact()
            .with_variant(ButtonVariant::Ghost)
            .w(px(nav_size))
            .h(px(nav_size))
            .p(px(0.0))
            .on_click(cx.listener(move |this, _, _, cx| {
                if loading {
                    this.toolbar_op(BrowserOp::Stop, cx);
                } else {
                    this.toolbar_op(BrowserOp::Reload, cx);
                }
            }));

        let omnibox = div()
            .id(("browser-address", id))
            .debug_selector(|| "browser-address".to_string())
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.0 * zoom))
            .h(px(CHROME_OMNIBOX_HEIGHT * zoom))
            .px(px(12.0 * zoom))
            .rounded(px(RADIUS_PILL * zoom))
            .bg(rgb(CHROME_OMNIBOX_BG))
            .border_1()
            .border_color(if address_focused {
                rgb(CHROME_BLUE)
            } else {
                rgb(CHROME_OMNIBOX_BORDER)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if let Some(address) = this.address.clone() {
                        address.update(cx, |state, cx| state.focus(window, cx));
                    }
                }),
            )
            .child(
                svg()
                    .path(if is_https {
                        "chrome-lock.svg"
                    } else {
                        "globe.svg"
                    })
                    .w(px(14.0 * zoom))
                    .h(px(14.0 * zoom))
                    .text_color(rgb(CHROME_TEXT_MUTED)),
            )
            .child(
                Input::new(&address)
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false)
                    .text_size(px(FONT_CARD_PATH * zoom))
                    .text_color(rgb(CHROME_TEXT))
                    .min_w_0()
                    .h_full()
                    .flex_1(),
            );

        #[cfg(test)]
        let client_menu_probe = self.client_menu_built.clone();

        // The whole chip is the trigger. `DropdownButton` is a split button:
        // its label does nothing and only the tiny caret opens the menu, the
        // dead click people report when they press "Computador".
        let mut client_button = Button::new(("browser-client-button", id))
            .icon(Icon::default().path(client_icon))
            .tooltip(client_label)
            .dropdown_caret(true)
            .compact()
            .with_variant(ButtonVariant::Ghost)
            .text_size(px(12.0 * zoom))
            .h(px(CHROME_CLIENT_HEIGHT * zoom))
            .px(px(6.0 * zoom));
        if !narrow {
            client_button = client_button.label(client_label);
        }
        let client_trigger = client_button.dropdown_menu_with_anchor(
            Corner::TopRight,
            move |menu: PopupMenu, _, _| {
                #[cfg(test)]
                client_menu_probe.store(true, std::sync::atomic::Ordering::Relaxed);
                let mut menu = menu;
                for client in &browser::BROWSER_CLIENTS {
                    let client: &'static BrowserClient = client;
                    let card = card_weak.clone();
                    let canvas = menu_canvas.clone();
                    menu = menu.item(
                        PopupMenuItem::new(client.label)
                            .checked(client.id == client_id)
                            .on_click(move |_, _, app| {
                                let _ = card.update(app, |this, cx| this.set_client(client, cx));
                                let _ = canvas.update(app, |canvas, cx| {
                                    canvas.persist_browser_client(workspace_id, id, client.id, cx)
                                });
                            }),
                    );
                }
                menu
            },
        );

        let client_chip = div()
            .id(("browser-client", id))
            .debug_selector(|| "browser-client".to_string())
            .flex()
            .flex_none()
            .items_center()
            .h(px(CHROME_CLIENT_HEIGHT * zoom))
            .px(px(3.0 * zoom))
            .rounded(px(RADIUS_PILL * zoom))
            .bg(rgb(CHROME_CLIENT_BG))
            .child(client_trigger);

        let toolbar = div()
            .id(("browser-toolbar", id))
            .debug_selector(|| "browser-toolbar".to_string())
            .flex()
            .flex_none()
            .items_center()
            .h(px(CHROME_TOOLBAR_HEIGHT * zoom))
            .px(px(8.0 * zoom))
            .gap(px(4.0 * zoom))
            .bg(rgb(CHROME_TOOLBAR_BG))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if this.connect_mode {
                        this.complete_connect(cx);
                        return;
                    }
                    let _ = this.canvas.upgrade().map(|canvas| {
                        canvas.update(cx, |canvas, cx| canvas.select(workspace_id, id, cx))
                    });
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(back)
            .child(forward)
            .child(reload)
            .child(omnibox)
            .when_some(address_error, |bar, error| {
                bar.child(
                    div()
                        .flex_none()
                        .max_w(px(180.0 * zoom))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(FONT_CARD_PATH * zoom))
                        .text_color(rgb(CHROME_ERROR_TEXT))
                        .child(error),
                )
            })
            .child(client_chip);

        let page = div()
            .id(("browser-body", id))
            .debug_selector(|| "browser-body".to_string())
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .bg(rgb(CHROME_PAGE_BG))
            .when(connect_mode, |body| body.cursor(CursorStyle::Crosshair))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if this.connect_mode {
                        this.complete_connect(cx);
                    } else if let Some(canvas) = this.canvas.upgrade() {
                        let _ = canvas.update(cx, |canvas, cx| canvas.select(workspace_id, id, cx));
                    }
                    cx.stop_propagation();
                }),
            )
            .child(body_content)
            .when(loading, |body| {
                body.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.0 * zoom))
                        .bg(rgb(CHROME_BLUE)),
                )
            });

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
                    let body = this.body_rect(cx);
                    let viewport = this.viewport();
                    let point = (f32::from(event.position.x), f32::from(event.position.y));
                    if let Some((x, y)) = browser::fit_click(body, viewport, point) {
                        #[cfg(test)]
                        {
                            *this.human_click_probe.lock().unwrap() = Some((x, y));
                        }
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
                let body = this.body_rect(cx);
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
            .bg(rgb(CHROME_PAGE_BG))
            .text_size(px(FONT_CARD_TITLE * zoom))
            .text_color(rgb(CHROME_TEXT))
            .when(selected, |card| {
                card.border_2()
                    .border_dashed()
                    .border_color(rgb(COLOR_SELECTION))
            })
            .when(!selected, |card| {
                card.border_1().border_color(rgb(COLOR_BORDER))
            })
            .when(connect_source, |card| {
                card.border_2().border_color(rgb(CONNECTION_SOURCE_COLOR))
            })
            .when(connect_mode, |card| card.cursor(CursorStyle::Crosshair))
            .child(tab_strip)
            .child(toolbar)
            .child(page)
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
