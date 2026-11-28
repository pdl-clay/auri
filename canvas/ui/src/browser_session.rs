//! One live headless Chromium per browser card.
//!
//! The UI thread never launches or talks to Chromium directly: [`BrowserSession::spawn`]
//! starts a worker thread that launches the browser, applies the emulated client,
//! starts a JPEG screencast and then serves commands. Screencast frames arrive as
//! [`BrowserEvent::Frame`] values; every command also publishes a fresh
//! [`BrowserEvent::Snapshot`].

use crate::browser::{BrowserClient, desktop_user_agent};
use auro::gpui::RenderImage;
use base64::Engine as _;
use headless_chrome::browser::tab::EventListener;
use headless_chrome::browser::tab::point::Point;
use headless_chrome::protocol::cdp::types::Event;
use headless_chrome::protocol::cdp::{Emulation, Input, Network, Page, Runtime};
use headless_chrome::{Browser, LaunchOptions, Tab};
use std::ffi::OsStr;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

/// How often a new frame may be acknowledged. Chromium waits for the ack
/// before painting the next one, so this is the frame-rate cap (60 fps).
/// The old 80 ms cap (~12.5 fps) plus every-second-frame produced a visibly
/// delayed page; the decode runs off the UI thread and already gates us.
const FRAME_ACK_INTERVAL: Duration = Duration::from_millis(16);

/// Full-page screenshots are capped so a pathological page cannot allocate
/// gigabytes for one image.
const MAX_FULL_PAGE_HEIGHT: u32 = 8000;

/// The app-exit net for Chromium processes.
///
/// Chromium does not die when its parent does, so a normal app exit would
/// leave a headless browser and all its children behind. Every launched
/// browser's main PID is recorded in this fixed table; one `atexit` handler
/// SIGKILLs whatever is still registered. Registration happens on the worker
/// right after launch and is cleared when the browser is gone, so a recycled
/// PID is never signalled. The handler only touches atomics and calls
/// `kill(2)`: no allocation, no locks, no panics (safe in `atexit`).
#[cfg(unix)]
mod exit_guard {
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    /// Concurrent browsers are bounded by this table, which must never grow.
    const SLOTS: usize = 64;

    static PIDS: [AtomicI32; SLOTS] = [const { AtomicI32::new(0) }; SLOTS];
    static HANDLER: AtomicBool = AtomicBool::new(false);

    /// SIGKILL every registered PID and clear the table.
    fn kill_all() {
        for slot in &PIDS {
            let pid = slot.swap(0, Ordering::SeqCst);
            if pid > 0 {
                // SAFETY: `kill` has no memory-safety requirements. A PID that
                // exited already only yields ESRCH.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }

    extern "C" fn at_exit() {
        kill_all();
    }

    fn ensure_handler() {
        if HANDLER.swap(true, Ordering::SeqCst) {
            return;
        }
        // SAFETY: the handler only touches atomics and calls `kill(2)`, both
        // valid at process exit.
        unsafe {
            libc::atexit(at_exit);
        }
    }

    /// Insert a PID without arming the handler. Used by `register` and by the
    /// unit test, which must not install an `atexit` hook in the test binary.
    fn insert(pid: u32) {
        if pid == 0 || pid > i32::MAX as u32 {
            return;
        }
        for slot in &PIDS {
            if slot
                .compare_exchange(0, pid as i32, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return;
            }
        }
    }

    pub(super) fn register(pid: u32) {
        ensure_handler();
        insert(pid);
    }

    /// Forget `pid`, which is no longer the browser's process (normal exit, or
    /// the session killed it and dropped the browser).
    pub(super) fn unregister(pid: u32) {
        if pid == 0 || pid > i32::MAX as u32 {
            return;
        }
        for slot in &PIDS {
            if slot
                .compare_exchange(pid as i32, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn insert_for_test(pid: u32) {
        insert(pid);
    }

    #[cfg(test)]
    pub(super) fn kill_registered_for_test() {
        kill_all();
    }
}

#[cfg(not(unix))]
mod exit_guard {
    pub(super) fn register(_pid: u32) {}
    pub(super) fn unregister(_pid: u32) {}
}

/// The state of the page at one instant, as shown in the card's address bar.
#[derive(Clone, Debug, PartialEq)]
pub struct BrowserSnapshot {
    pub url: String,
    pub title: String,
    pub client_id: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub ready: bool,
}

/// Everything the worker pushes at the UI.
pub enum BrowserEvent {
    Frame(Arc<RenderImage>),
    Snapshot(BrowserSnapshot),
    Unavailable(String),
}

/// What a command produced.
#[derive(Debug)]
pub enum BrowserOutcome {
    Done,
    State(BrowserSnapshot),
    Screenshot {
        path: PathBuf,
        width: u32,
        height: u32,
        snapshot: BrowserSnapshot,
    },
}

/// One thing the UI (or the CLI through it) asks the browser to do.
pub enum BrowserOp {
    Goto(String),
    Back,
    Forward,
    Reload,
    Stop,
    Client(&'static BrowserClient),
    /// Set the emulated page viewport to the card's page rectangle. A real
    /// browser lays the page out at the window size; the client profile still
    /// supplies UA, touch and DPR.
    Viewport { width: u32, height: u32 },
    /// Resize the captured JPEG to the card's on-screen page rectangle.
    /// The viewport stays the card's CSS size; the capture is the physical
    /// screen size, which keeps the decode cheap without changing the layout.
    FrameSize { width: u32, height: u32 },
    Click {
        x: f64,
        y: f64,
    },
    ClickSelector(String),
    Scroll {
        x: Option<f64>,
        y: Option<f64>,
        dx: f64,
        dy: f64,
    },
    Type {
        selector: Option<String>,
        text: String,
    },
    Key(String),
    Screenshot {
        path: PathBuf,
        full_page: bool,
    },
    State,
    Shutdown,
}

struct Command {
    op: BrowserOp,
    reply: Option<SyncSender<Result<BrowserOutcome, String>>>,
}

/// A handle to one running browser. Dropping it shuts the worker and the
/// browser process down; the temporary profile is removed either way.
pub struct BrowserSession {
    /// `None` once [`Drop`] has closed the queue so the worker can exit.
    commands: Option<mpsc::Sender<Command>>,
    done: mpsc::Receiver<()>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Chromium's main process id, published by the worker after launch.
    pid: Arc<AtomicU32>,
    profile: PathBuf,
    /// Set by [`Drop`] so a worker still inside the launch can abandon it.
    shutdown: Arc<AtomicBool>,
}

impl BrowserSession {
    /// Start a worker that launches Chromium and navigates to `url`.
    ///
    /// Only the profile directory is created here; the browser starts on the
    /// worker so a slow launch never freezes the UI. A launch failure arrives
    /// as [`BrowserEvent::Unavailable`] and later commands fail immediately
    /// with `browser_unavailable` instead of hanging until their timeout.
    pub fn spawn(
        client: &'static BrowserClient,
        url: String,
        chrome: PathBuf,
        sandbox: bool,
        profile: PathBuf,
    ) -> std::io::Result<(Self, async_channel::Receiver<BrowserEvent>)> {
        if let Some(parent) = profile.parent() {
            secure_dir(parent)?;
        }
        secure_dir(&profile)?;

        // Room for one pending snapshot and one frame: a static page paints a
        // single frame, and with a one-slot queue that frame lost the race
        // with the startup snapshot and the card stayed blank forever.
        let (event_tx, event_rx) = async_channel::bounded(2);
        let (command_tx, command_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let pid = Arc::new(AtomicU32::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));

        let worker_pid = Arc::clone(&pid);
        let worker_shutdown = Arc::clone(&shutdown);
        let worker_profile = profile.clone();
        let worker = std::thread::Builder::new()
            .name("auri-browser".to_string())
            .spawn(move || {
                worker(
                    client,
                    url,
                    chrome,
                    sandbox,
                    worker_profile,
                    event_tx,
                    command_rx,
                    worker_pid,
                    worker_shutdown,
                    done_tx,
                )
            })?;

        Ok((
            Self {
                commands: Some(command_tx),
                done: done_rx,
                worker: Some(worker),
                pid,
                profile,
                shutdown,
            },
            event_rx,
        ))
    }

    /// Send an op and wait up to `timeout` for its result.
    pub fn command(&self, op: BrowserOp, timeout: Duration) -> Result<BrowserOutcome, String> {
        let Some(commands) = &self.commands else {
            return Err("browser_unavailable: session already shut down".to_string());
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        commands
            .send(Command {
                op,
                reply: Some(reply_tx),
            })
            .map_err(|_| "browser_unavailable: browser worker ended".to_string())?;
        match reply_rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                Err("browser_timeout: the browser did not answer".to_string())
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err("browser_unavailable: browser worker ended".to_string())
            }
        }
    }

    /// Test-only: Chromium's main process id once the worker published it.
    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        match self.pid.load(Ordering::Relaxed) {
            0 => None,
            pid => Some(pid),
        }
    }

    /// Queue an op without waiting for it to finish.
    pub fn send(&self, op: BrowserOp) -> Result<(), String> {
        let Some(commands) = &self.commands else {
            return Err("browser_unavailable: session already shut down".to_string());
        };
        commands
            .send(Command { op, reply: None })
            .map_err(|_| "browser_unavailable: browser worker ended".to_string())
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = self.send(BrowserOp::Shutdown);
        // Closing the queue also wakes a worker that is waiting on it.
        self.commands.take();
        let finished = self.done.recv_timeout(Duration::from_millis(500)).is_ok();
        if !finished {
            let pid = self.pid.load(Ordering::Relaxed);
            if pid == 0 {
                // The worker is still inside the launch and has no process to
                // signal yet. Detach instead of blocking the UI thread until
                // the launch returns; the worker sees `shutdown`, tears the
                // browser down and removes the profile on its own.
                return;
            }
            // A wedged Chromium cannot be asked to exit; the worker is about
            // to lose its transport and finish on its own.
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let pid = self.pid.load(Ordering::Relaxed);
        if pid != 0 {
            // A clean worker exit already unregistered; this also covers a
            // session that killed a wedged browser before joining.
            exit_guard::unregister(pid);
        }
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

fn secure_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

/// Create the screenshot's parent only when it is missing.
///
/// An existing directory keeps its permissions: the path comes from the user,
/// so chmod-ing it would silently lock down something like `/tmp`.
fn ensure_screenshot_dir(path: &Path) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() || parent.exists() {
        return Ok(());
    }
    secure_dir(parent)
}

#[allow(clippy::too_many_arguments)]
fn worker(
    client: &'static BrowserClient,
    url: String,
    chrome: PathBuf,
    sandbox: bool,
    profile: PathBuf,
    events: async_channel::Sender<BrowserEvent>,
    commands: mpsc::Receiver<Command>,
    pid: Arc<AtomicU32>,
    shutdown: Arc<AtomicBool>,
    done: mpsc::Sender<()>,
) {
    if let Err(detail) = run(
        client, url, chrome, sandbox, &profile, &events, &commands, &pid, &shutdown,
    ) {
        let _ = events.force_send(BrowserEvent::Unavailable(detail.clone()));
        drain_commands(&commands, &detail);
    }
    let _ = std::fs::remove_dir_all(&profile);
    let _ = done.send(());
}

/// Reply to everything already queued with the same startup failure, so a
/// caller sees `browser_unavailable` instead of waiting for `browser_timeout`.
fn drain_commands(commands: &mpsc::Receiver<Command>, detail: &str) {
    while let Ok(command) = commands.recv() {
        let shutdown = matches!(command.op, BrowserOp::Shutdown);
        if let Some(reply) = command.reply {
            let _ = reply.send(Err(format!("browser_unavailable: {detail}")));
        }
        if shutdown {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    client: &'static BrowserClient,
    url: String,
    chrome: PathBuf,
    sandbox: bool,
    profile: &Path,
    events: &async_channel::Sender<BrowserEvent>,
    commands: &mpsc::Receiver<Command>,
    pid: &AtomicU32,
    shutdown: &AtomicBool,
) -> Result<(), String> {
    let navigating = Arc::new(AtomicBool::new(false));
    let options = LaunchOptions::default_builder()
        .headless(true)
        .sandbox(sandbox)
        .path(Some(chrome))
        .user_data_dir(Some(profile.to_path_buf()))
        .window_size(Some((client.width, client.height)))
        // The crate injects `--disable-gpu` unless this is set. Google's
        // compositing on SwiftShader was the 2 fps baseline; the host has a
        // real GPU and headless Chrome can use it.
        .enable_gpu(true)
        .idle_browser_timeout(Duration::from_secs(3600))
        .args(vec![
            OsStr::new("--disable-blink-features=AutomationControlled"),
            OsStr::new("--ignore-gpu-blocklist"),
            OsStr::new("--enable-gpu-rasterization"),
        ])
        .build()
        .map_err(|error| format!("browser launch options: {error}"))?;

    let browser =
        Browser::new(options).map_err(|error| format!("browser launch failed: {error:#}"))?;
    // The card was removed while this launch was in flight: nobody will use
    // the browser, so kill it now; the worker removes the profile on exit.
    if shutdown.load(Ordering::Relaxed) {
        if let Some(id) = browser.get_process_id() {
            unsafe {
                libc::kill(id as i32, libc::SIGKILL);
            }
        }
        return Ok(());
    }
    let Some(id) = browser.get_process_id() else {
        // Without a PID there is nothing for the exit guard to signal; the
        // browser object still owns teardown.
        return serve(browser, client, url, events, commands, navigating);
    };
    // Registered before the session serves any command, so a normal app exit
    // at any point from here on kills this Chromium. `serve` owns the browser
    // and drops it before returning, so the slot is cleared only after the
    // process is gone and its PID cannot be reused while registered.
    exit_guard::register(id);
    pid.store(id, Ordering::Relaxed);
    let result = serve(browser, client, url, events, commands, navigating);
    exit_guard::unregister(id);
    result
}

/// Drive one launched browser until its command queue closes. Owns the
/// `Browser`, so every return path has dropped (and thus terminated) it.
fn serve(
    browser: Browser,
    client: &'static BrowserClient,
    url: String,
    events: &async_channel::Sender<BrowserEvent>,
    commands: &mpsc::Receiver<Command>,
    navigating: Arc<AtomicBool>,
) -> Result<(), String> {
    let headless_agent = browser
        .get_version()
        .map_err(|error| format!("browser version failed: {error:#}"))?
        .user_agent;

    let tab = browser
        .new_tab()
        .map_err(|error| format!("browser tab failed: {error:#}"))?;
    let mut client = client;
    // A card sends `Viewport` to match its page rectangle. Until then (and in
    // headless session tests) the client's catalog size is the viewport.
    let mut viewport: Option<(u32, u32)> = None;
    let effective = viewport.unwrap_or((client.width, client.height));
    apply_client(&tab, client, effective, &headless_agent)?;

    let (raw_tx, raw_rx) = mpsc::sync_channel::<(String, u32)>(4);
    let listener_tx = raw_tx.clone();
    let listener_navigating = Arc::clone(&navigating);
    let listener: Arc<dyn EventListener<Event> + Send + Sync> = Arc::new(move |event: &Event| {
        match event {
            Event::PageScreencastFrame(frame) => {
                // Dropping stale frames is what keeps the UI responsive.
                let _ = listener_tx.try_send((frame.params.data.clone(), frame.params.session_id));
            }
            // The main document finished loading, so `ready` may report true
            // again even if the URL still lags in target info.
            Event::PageLoadEventFired(_) => {
                listener_navigating.store(false, Ordering::Relaxed);
            }
            _ => {}
        }
    });
    // Install the listener before the first navigation so its load event is
    // not lost; otherwise the initial snapshot would never claim ready.
    let listener = tab
        .add_event_listener(listener)
        .map_err(|error| format!("browser screencast listener failed: {error:#}"))?;
    // The pump must be the only receiver so the channel closes on teardown.
    drop(raw_tx);

    // Start the screencast on the initial document so it is not racing the
    // first navigation's target transition ("Not attached to an active
    // page"); frames keep flowing across the navigation. The card replaces
    // this initial full-viewport size with its actual display rectangle.
    let mut frame_size = (client.width, client.height);
    start_screencast(&tab, frame_size)?;

    navigating.store(true, Ordering::Relaxed);
    if let Err(error) = tab.navigate_to(&url) {
        navigating.store(false, Ordering::Relaxed);
        return Err(format!("browser navigation failed: {error:#}"));
    }

    let pump_tab = Arc::clone(&tab);
    let pump_events = events.clone();
    let pump = std::thread::Builder::new()
        .name("auri-browser-frames".to_string())
        .spawn(move || pump_frames(pump_tab, raw_rx, pump_events))
        .map_err(|error| format!("browser frame pump failed: {error}"))?;

    // The initial snapshot must not be dropped under a burst of frames, and
    // must never block the worker if the UI stops polling: `force_send`
    // replaces whatever is queued instead of waiting for room.
    if let Ok(snapshot) = snapshot(
        &tab,
        client,
        viewport.unwrap_or((client.width, client.height)),
        &navigating,
    ) {
        let _ = events.force_send(BrowserEvent::Snapshot(snapshot));
    }

    while let Ok(command) = commands.recv() {
        let Command { op, reply } = command;
        if matches!(op, BrowserOp::Shutdown) {
            if let Some(reply) = reply {
                let _ = reply.send(Ok(BrowserOutcome::Done));
            }
            break;
        }

        // No URL polling here. It delayed every click/Enter by up to 250 ms,
        // which is exactly the input lag felt in the page. The post-command
        // snapshot and the separate `state` verb already expose navigation.
        let result = handle(
            &tab,
            &mut client,
            &headless_agent,
            op,
            &navigating,
            &mut viewport,
            &mut frame_size,
        );
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
        if let Ok(snapshot) = snapshot(
            &tab,
            client,
            viewport.unwrap_or((client.width, client.height)),
            &navigating,
        ) {
            let _ = events.try_send(BrowserEvent::Snapshot(snapshot));
        }
    }

    let _ = tab.stop_screencast();
    let _ = tab.remove_event_listener(&listener);
    let _ = pump.join();
    drop(tab);
    drop(browser);
    Ok(())
}

fn start_screencast(tab: &Tab, frame_size: (u32, u32)) -> Result<(), String> {
    tab.start_screencast(
        Some(Page::StartScreencastFormatOption::Jpeg),
        Some(60),
        Some(frame_size.0),
        Some(frame_size.1),
        None,
    )
    .map_err(|error| format!("browser screencast failed: {error:#}"))?;
    Ok(())
}

fn apply_client(
    tab: &Tab,
    client: &'static BrowserClient,
    viewport: (u32, u32),
    headless_agent: &str,
) -> Result<(), String> {
    tab.call_method(Emulation::SetDeviceMetricsOverride {
        width: viewport.0,
        height: viewport.1,
        device_scale_factor: client.device_scale_factor,
        mobile: client.mobile,
        scale: None,
        screen_width: Some(viewport.0),
        screen_height: Some(viewport.1),
        position_x: None,
        position_y: None,
        dont_set_visible_size: None,
        screen_orientation: None,
        viewport: None,
        display_feature: None,
        device_posture: None,
    })
    .map_err(|error| format!("browser viewport failed: {error:#}"))?;

    tab.call_method(Emulation::SetTouchEmulationEnabled {
        enabled: client.mobile,
        max_touch_points: Some(5),
    })
    .map_err(|error| format!("browser touch emulation failed: {error:#}"))?;

    tab.call_method(Emulation::SetEmitTouchEventsForMouse {
        enabled: client.mobile,
        configuration: Some(if client.mobile {
            Emulation::SetEmitTouchEventsForMouseConfigurationOption::Mobile
        } else {
            Emulation::SetEmitTouchEventsForMouseConfigurationOption::Desktop
        }),
    })
    .map_err(|error| format!("browser touch mouse failed: {error:#}"))?;

    let user_agent = match client.user_agent {
        Some(agent) => agent.to_string(),
        None => desktop_user_agent(headless_agent),
    };
    tab.call_method(Network::SetUserAgentOverride {
        user_agent,
        accept_language: Some(client.accept_language.to_string()),
        platform: Some(client.platform.to_string()),
        user_agent_metadata: None,
    })
    .map_err(|error| format!("browser user agent failed: {error:#}"))?;

    tab.call_method(Emulation::SetLocaleOverride {
        locale: Some(client.locale.to_string()),
    })
    .map_err(|error| format!("browser locale failed: {error:#}"))?;

    Ok(())
}

fn handle(
    tab: &Tab,
    client: &mut &'static BrowserClient,
    headless_agent: &str,
    op: BrowserOp,
    navigating: &AtomicBool,
    viewport: &mut Option<(u32, u32)>,
    frame_size: &mut (u32, u32),
) -> Result<BrowserOutcome, String> {
    let effective = viewport.unwrap_or((client.width, client.height));
    match op {
        BrowserOp::Goto(url) => {
            navigating.store(true, Ordering::Relaxed);
            if let Err(error) = tab.navigate_to(&url) {
                navigating.store(false, Ordering::Relaxed);
                return Err(format!("goto failed: {error:#}"));
            }
        }
        BrowserOp::Back => {
            navigating.store(true, Ordering::Relaxed);
            if let Err(error) = evaluate(tab, "history.back()") {
                navigating.store(false, Ordering::Relaxed);
                return Err(error);
            }
        }
        BrowserOp::Forward => {
            navigating.store(true, Ordering::Relaxed);
            if let Err(error) = evaluate(tab, "history.forward()") {
                navigating.store(false, Ordering::Relaxed);
                return Err(error);
            }
        }
        BrowserOp::Reload => {
            navigating.store(true, Ordering::Relaxed);
            if let Err(error) = tab.reload(true, None) {
                navigating.store(false, Ordering::Relaxed);
                return Err(format!("reload failed: {error:#}"));
            }
        }
        BrowserOp::Stop => {
            tab.stop_loading()
                .map_err(|error| format!("stop failed: {error:#}"))?;
            navigating.store(false, Ordering::Relaxed);
        }
        BrowserOp::Client(next) => {
            let next_viewport = viewport.unwrap_or((next.width, next.height));
            apply_client(tab, next, next_viewport, headless_agent)?;
            *client = next;
            navigating.store(true, Ordering::Relaxed);
            if let Err(error) = tab.reload(true, None) {
                navigating.store(false, Ordering::Relaxed);
                return Err(format!("reload failed: {error:#}"));
            }
            // The capture size is fixed when the screencast starts; the
            // client switch needs a new one, while the frame size stays the
            // card's display rectangle.
            tab.stop_screencast()
                .map_err(|error| format!("browser screencast stop failed: {error:#}"))?;
            start_screencast(tab, *frame_size)?;
        }
        BrowserOp::Viewport { width, height } => {
            if width == 0 || height == 0 {
                return Err("invalid viewport".to_string());
            }
            if *viewport == Some((width, height)) {
                return Ok(BrowserOutcome::Done);
            }
            *viewport = Some((width, height));
            apply_client(tab, client, (width, height), headless_agent)?;
        }
        BrowserOp::FrameSize { width, height } => {
            if width == 0 || height == 0 {
                return Err("invalid frame size".to_string());
            }
            if *frame_size == (width, height) {
                return Ok(BrowserOutcome::Done);
            }
            *frame_size = (width, height);
            tab.stop_screencast()
                .map_err(|error| format!("browser screencast stop failed: {error:#}"))?;
            start_screencast(tab, *frame_size)?;
        }
        BrowserOp::Click { x, y } => {
            if client.mobile {
                dispatch_touch(tab, x, y, true)?;
                dispatch_touch(tab, x, y, false)?;
            } else {
                tab.click_point(Point { x, y })
                    .map_err(|error| format!("click failed: {error:#}"))?;
            }
        }
        BrowserOp::ClickSelector(selector) => {
            tab.find_element(&selector)
                .map_err(|error| format!("selector {selector} failed: {error:#}"))?
                .click()
                .map_err(|error| format!("click on {selector} failed: {error:#}"))?;
        }
        BrowserOp::Scroll { x, y, dx, dy } => {
            tab.call_method(Input::DispatchMouseEvent {
                Type: Input::DispatchMouseEventTypeOption::MouseWheel,
                x: x.unwrap_or(f64::from(effective.0) / 2.0),
                y: y.unwrap_or(f64::from(effective.1) / 2.0),
                modifiers: None,
                timestamp: None,
                button: None,
                buttons: None,
                click_count: None,
                force: None,
                tangential_pressure: None,
                tilt_x: None,
                tilt_y: None,
                twist: None,
                delta_x: Some(dx),
                delta_y: Some(dy),
                pointer_Type: None,
            })
            .map_err(|error| format!("scroll failed: {error:#}"))?;
        }
        BrowserOp::Type { selector, text } => match selector {
            Some(selector) => {
                tab.find_element(&selector)
                    .map_err(|error| format!("selector {selector} failed: {error:#}"))?
                    .type_into(&text)
                    .map_err(|error| format!("typing into {selector} failed: {error:#}"))?;
            }
            None => {
                tab.call_method(Input::InsertText { text })
                    .map_err(|error| format!("typing failed: {error:#}"))?;
            }
        },
        BrowserOp::Key(key) => {
            tab.press_key(&key)
                .map_err(|error| format!("key {key} failed: {error:#}"))?;
        }
        BrowserOp::Screenshot { path, full_page } => {
            let (width, height, snapshot) =
                screenshot(tab, client, effective, &path, full_page, navigating)?;
            return Ok(BrowserOutcome::Screenshot {
                path,
                width,
                height,
                snapshot,
            });
        }
        BrowserOp::State => {
            let snapshot = snapshot(tab, client, effective, navigating)?;
            return Ok(BrowserOutcome::State(snapshot));
        }
        BrowserOp::Shutdown => {}
    }
    Ok(BrowserOutcome::Done)
}

fn evaluate(tab: &Tab, expression: &str) -> Result<(), String> {
    tab.call_method(Runtime::Evaluate {
        expression: expression.to_string(),
        object_group: None,
        include_command_line_api: None,
        silent: None,
        context_id: None,
        return_by_value: None,
        generate_preview: None,
        user_gesture: None,
        await_promise: None,
        throw_on_side_effect: None,
        timeout: None,
        disable_breaks: None,
        repl_mode: None,
        allow_unsafe_eval_blocked_by_csp: None,
        unique_context_id: None,
        serialization_options: None,
    })
    .map_err(|error| format!("evaluate {expression} failed: {error:#}"))?;
    Ok(())
}

fn dispatch_touch(tab: &Tab, x: f64, y: f64, start: bool) -> Result<(), String> {
    let touch_points = if start {
        vec![Input::TouchPoint {
            x,
            y,
            radius_x: None,
            radius_y: None,
            rotation_angle: None,
            force: None,
            tangential_pressure: None,
            tilt_x: None,
            tilt_y: None,
            twist: None,
            id: Some(0.0),
        }]
    } else {
        Vec::new()
    };
    tab.call_method(Input::DispatchTouchEvent {
        Type: if start {
            Input::DispatchTouchEventTypeOption::TouchStart
        } else {
            Input::DispatchTouchEventTypeOption::TouchEnd
        },
        touch_points,
        modifiers: None,
        timestamp: None,
    })
    .map_err(|error| format!("touch failed: {error:#}"))?;
    Ok(())
}

/// A page is ready only when the current document finished loading and no
/// navigation this session started is still pending. Target info and
/// `document.readyState` describe the old document until the new one commits,
/// so the flag is what keeps `state` from claiming the previous page is ready.
fn is_ready(document_complete: bool, navigating: bool) -> bool {
    document_complete && !navigating
}

fn snapshot(
    tab: &Tab,
    client: &BrowserClient,
    viewport: (u32, u32),
    navigating: &AtomicBool,
) -> Result<BrowserSnapshot, String> {
    let url = tab.get_url();
    let title = tab
        .get_title()
        .map_err(|error| format!("snapshot title failed: {error:#}"))?;
    let evaluated = tab
        .call_method(Runtime::Evaluate {
            expression: "({sx: scrollX, sy: scrollY, ready: document.readyState === \"complete\"})"
                .to_string(),
            object_group: None,
            include_command_line_api: None,
            silent: None,
            context_id: None,
            return_by_value: Some(true),
            generate_preview: None,
            user_gesture: None,
            await_promise: None,
            throw_on_side_effect: None,
            timeout: None,
            disable_breaks: None,
            repl_mode: None,
            allow_unsafe_eval_blocked_by_csp: None,
            unique_context_id: None,
            serialization_options: None,
        })
        .map_err(|error| format!("snapshot evaluate failed: {error:#}"))?;
    let value = evaluated
        .result
        .value
        .ok_or_else(|| "snapshot: evaluate returned no value".to_string())?;
    Ok(BrowserSnapshot {
        url,
        title,
        client_id: client.id.to_string(),
        viewport_width: viewport.0,
        viewport_height: viewport.1,
        scroll_x: value.get("sx").and_then(|v| v.as_f64()).unwrap_or(0.0),
        scroll_y: value.get("sy").and_then(|v| v.as_f64()).unwrap_or(0.0),
        ready: is_ready(
            value
                .get("ready")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            navigating.load(Ordering::Relaxed),
        ),
    })
}

fn screenshot(
    tab: &Tab,
    client: &BrowserClient,
    viewport: (u32, u32),
    path: &Path,
    full_page: bool,
    navigating: &AtomicBool,
) -> Result<(u32, u32, BrowserSnapshot), String> {
    let (width, height) = if full_page {
        let metrics = tab
            .call_method(Page::GetLayoutMetrics(None))
            .map_err(|error| format!("layout metrics failed: {error:#}"))?;
        let size = metrics.css_content_size;
        let width = size.width.ceil().max(1.0) as u32;
        let height = (size.height.ceil().max(1.0) as u32).min(MAX_FULL_PAGE_HEIGHT);
        (width, height)
    } else {
        viewport
    };

    let captured = tab
        .call_method(Page::CaptureScreenshot {
            format: Some(Page::CaptureScreenshotFormatOption::Png),
            quality: None,
            clip: Some(Page::Viewport {
                x: 0.0,
                y: 0.0,
                width: f64::from(width),
                height: f64::from(height),
                // Chrome works in device pixels; dividing by the scale factor
                // keeps the PNG in the CSS pixels clicks and scrolls use.
                scale: 1.0 / client.device_scale_factor,
            }),
            from_surface: Some(true),
            capture_beyond_viewport: Some(full_page),
            optimize_for_speed: None,
        })
        .map_err(|error| format!("screenshot failed: {error:#}"))?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(captured.data)
        .map_err(|error| format!("screenshot decode failed: {error}"))?;

    ensure_screenshot_dir(path).map_err(|error| format!("screenshot directory failed: {error}"))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("screenshot file failed: {error}"))?;
    file.write_all(&png)
        .map_err(|error| format!("screenshot write failed: {error}"))?;

    let (png_width, png_height) =
        png_size(&png).ok_or_else(|| "screenshot: not a PNG".to_string())?;
    if (png_width, png_height) != (width, height) {
        return Err(format!(
            "screenshot: expected {width}x{height} CSS pixels, got {png_width}x{png_height}"
        ));
    }

    Ok((
        png_width,
        png_height,
        snapshot(tab, client, viewport, navigating)?,
    ))
}

/// Read the IHDR width and height out of a PNG file.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let width = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?);
    Some((width, height))
}

/// Decode one JPEG screencast frame into the BGRA image GPUI paints.
fn decode_screencast_frame(data: &str) -> Result<Arc<RenderImage>, String> {
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|error| format!("frame base64 failed: {error}"))?;
    let image = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
        .map_err(|error| format!("frame decode failed: {error}"))?;
    let mut rgba = image.to_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let frame = image::Frame::new(rgba);
    Ok(Arc::new(RenderImage::new([frame])))
}

/// Queue one decoded frame.
///
/// A static page paints exactly one frame, so losing it to a busy queue would
/// leave the card blank until the page paints again. Snapshots share this
/// channel; wait briefly for room instead of dropping the frame, then fall
/// back to dropping it (a newer frame will follow when the page changes).
fn queue_frame(events: &async_channel::Sender<BrowserEvent>, frame: Arc<RenderImage>) {
    let mut pending = BrowserEvent::Frame(frame);
    for _ in 0..20 {
        match events.try_send(pending) {
            Ok(()) => return,
            Err(async_channel::TrySendError::Full(event)) => {
                pending = event;
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(async_channel::TrySendError::Closed(_)) => return,
        }
    }
}

/// Throttle acks, decode frames off the worker and forward the newest one.
fn pump_frames(
    tab: Arc<Tab>,
    raw: mpsc::Receiver<(String, u32)>,
    events: async_channel::Sender<BrowserEvent>,
) {
    let mut last_ack: Option<Instant> = None;
    while let Ok((data, session_id)) = raw.recv() {
        if let Some(last) = last_ack {
            let elapsed = last.elapsed();
            if elapsed < FRAME_ACK_INTERVAL {
                std::thread::sleep(FRAME_ACK_INTERVAL - elapsed);
            }
        }
        if let Ok(frame) = decode_screencast_frame(&data) {
            queue_frame(&events, frame);
        }
        // Chrome does not paint another frame until this one is acknowledged,
        // even when it could not be decoded.
        let _ = tab.ack_screencast(session_id);
        last_ack = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::{client_by_id, discover_chrome};

    #[test]
    fn jpeg_frames_decode_to_bgra_render_images() {
        // JPEG has no alpha channel, so the encoder takes RGB bytes. The
        // source is blue: in the BGRA buffer GPUI expects, blue is byte 0 and
        // red is byte 2.
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode(
                &[0, 0, 255].repeat(64),
                8,
                8,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
        let frame = decode_screencast_frame(&b64).unwrap();
        assert_eq!(frame.size(0).width.0, 8);
        assert_eq!(frame.size(0).height.0, 8);
        let bytes = frame.as_bytes(0).unwrap();
        assert!(
            bytes[0] > 200,
            "blue lands first (BGRA): {:?}",
            &bytes[0..4]
        );
        assert!(bytes[2] < 64, "red lands third (BGRA): {:?}", &bytes[0..4]);
        assert_eq!(bytes[3], 255);
    }

    #[test]
    fn png_dimensions_are_read_from_the_header() {
        let png = [
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
            0, 1, 144, 0, 0, 3, 132, 8, 6, 0, 0, 0,
        ];
        assert_eq!(png_size(&png), Some((400, 900)));
    }

    #[test]
    fn screenshot_parent_does_not_chmod_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing");
        std::fs::create_dir(&existing).unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755)).unwrap();

        ensure_screenshot_dir(&existing.join("shot.png")).unwrap();
        let mode = std::fs::metadata(&existing).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "an existing directory keeps its permissions");

        let missing = dir.path().join("missing").join("shot.png");
        ensure_screenshot_dir(&missing).unwrap();
        let created = missing.parent().unwrap();
        assert!(created.is_dir());
        let mode = std::fs::metadata(created).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "a created screenshot directory is private");
    }

    #[cfg(unix)]
    #[test]
    fn app_exit_guard_kills_only_registered_processes() {
        use std::process::Command;

        let mut registered = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = registered.id();
        exit_guard::insert_for_test(pid);

        let mut unregistered = Command::new("sleep").arg("30").spawn().unwrap();
        exit_guard::insert_for_test(unregistered.id());
        exit_guard::unregister(unregistered.id());

        // Same loop the `atexit` handler runs; the test never arms the hook.
        exit_guard::kill_registered_for_test();

        let mut died = false;
        for _ in 0..100 {
            if matches!(registered.try_wait(), Ok(Some(_))) {
                died = true;
                break;
            }
            if unsafe { libc::kill(pid as i32, 0) } != 0 {
                died = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(died, "a registered browser PID must be SIGKILLed");
        let _ = registered.kill();
        let _ = registered.wait();

        assert!(
            matches!(unregistered.try_wait(), Ok(None)),
            "an unregistered PID must not be signalled"
        );
        let _ = unregistered.kill();
        let _ = unregistered.wait();
    }

    #[test]
    fn ready_needs_a_complete_document_and_no_pending_navigation() {
        assert!(is_ready(true, false));
        assert!(!is_ready(false, false), "an incomplete document is not ready");
        assert!(
            !is_ready(true, true),
            "the previous document must not report ready mid-navigation"
        );
        assert!(!is_ready(false, true));
    }

    #[test]
    fn dropping_during_launch_detaches_instead_of_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let chrome = dir.path().join("slow-chrome");
        std::fs::write(&chrome, "#!/bin/sh\nsleep 2\n").unwrap();
        let mut perms = std::fs::metadata(&chrome).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&chrome, perms).unwrap();

        let client = client_by_id("desktop").unwrap();
        let (session, _events) = BrowserSession::spawn(
            client,
            "about:blank".into(),
            chrome,
            true,
            dir.path().join("profile"),
        )
        .unwrap();
        let started = Instant::now();
        drop(session);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "removing a Starting card must not wait for the launch: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn launch_failure_surfaces_as_browser_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let client = client_by_id("desktop").unwrap();
        let (session, events) = BrowserSession::spawn(
            client,
            "about:blank".into(),
            PathBuf::from("/nonexistent/chrome-does-not-exist"),
            true,
            dir.path().join("profile"),
        )
        .unwrap();
        match events.recv_blocking() {
            Ok(BrowserEvent::Unavailable(detail)) => assert!(!detail.is_empty()),
            _ => panic!("expected an unavailable event"),
        }
        let error = session
            .command(BrowserOp::State, Duration::from_secs(1))
            .unwrap_err();
        assert!(error.starts_with("browser_unavailable"), "{error}");
    }

    fn next_snapshot(events: &async_channel::Receiver<BrowserEvent>) -> BrowserSnapshot {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "no snapshot before the deadline");
            match events.recv_blocking() {
                Ok(BrowserEvent::Snapshot(snapshot)) => return snapshot,
                Ok(BrowserEvent::Frame(_)) => {}
                Ok(BrowserEvent::Unavailable(detail)) => {
                    panic!("browser unavailable: {detail}")
                }
                Err(error) => panic!("event channel closed: {error}"),
            }
        }
    }

    #[test]
    #[ignore = "requires a local Chromium; run with AURI_CHROME=... cargo test -p canvas-ui browser_session::tests::chrome_smoke -- --ignored --nocapture"]
    fn chrome_smoke_clicks_scrolls_emulates_mobile_and_writes_a_png() {
        let chrome = discover_chrome().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let html = r#"<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><body style="height:3000px"><button id=b style="margin:200px 100px;width:120px;height:40px">CLICK</button><script>let n=0;b.onclick=()=>{n++;document.title='clicks:'+n}</script></body>"#;
        let url = format!(
            "data:text/html;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(html)
        );
        let client = client_by_id("pixel-8").unwrap();
        let (session, events) = BrowserSession::spawn(
            client,
            "about:blank".into(),
            chrome.path,
            true,
            dir.path().join("profile"),
        )
        .unwrap();
        let first = next_snapshot(&events);
        assert_eq!(first.viewport_width, 412);
        session
            .command(BrowserOp::Goto(url), Duration::from_secs(3))
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        session
            .command(
                BrowserOp::Click { x: 160.0, y: 220.0 },
                Duration::from_secs(3),
            )
            .unwrap();
        let after_click = session
            .command(BrowserOp::State, Duration::from_secs(3))
            .unwrap();
        assert!(matches!(after_click, BrowserOutcome::State(s) if s.title.starts_with("clicks:")));
        session
            .command(
                BrowserOp::Scroll {
                    x: None,
                    y: None,
                    dx: 0.0,
                    dy: 600.0,
                },
                Duration::from_secs(3),
            )
            .unwrap();
        let after_scroll = session
            .command(BrowserOp::State, Duration::from_secs(3))
            .unwrap();
        assert!(matches!(after_scroll, BrowserOutcome::State(s) if s.scroll_y > 500.0));
        let shot = session
            .command(
                BrowserOp::Screenshot {
                    path: dir.path().join("shot.png"),
                    full_page: false,
                },
                Duration::from_secs(3),
            )
            .unwrap();
        assert!(matches!(
            shot,
            BrowserOutcome::Screenshot {
                width: 412,
                height: 915,
                ..
            }
        ));
        assert_eq!(
            std::fs::read(dir.path().join("shot.png")).unwrap()[1..4],
            *b"PNG"
        );

        // Switching to a wider client must resize the viewport and the
        // screencast frame cap, not just the emulated metrics.
        session
            .command(
                BrowserOp::Client(client_by_id("desktop").unwrap()),
                Duration::from_secs(3),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let switched = session
            .command(BrowserOp::State, Duration::from_secs(3))
            .unwrap();
        assert!(
            matches!(switched, BrowserOutcome::State(s) if s.viewport_width == 1440),
            "client switch must update the viewport"
        );
        let desktop_shot = session
            .command(
                BrowserOp::Screenshot {
                    path: dir.path().join("shot-desktop.png"),
                    full_page: false,
                },
                Duration::from_secs(3),
            )
            .unwrap();
        assert!(matches!(
            desktop_shot,
            BrowserOutcome::Screenshot {
                width: 1440,
                height: 900,
                ..
            }
        ));

        let profile = dir.path().join("profile");
        drop(session);
        assert!(
            !profile.exists(),
            "teardown must remove the temporary profile"
        );
    }

    #[test]
    #[ignore = "requires a local Chromium; run with AURI_CHROME=... cargo test -p canvas-ui browser_session::tests::live_frame_rate_and_click_latency -- --ignored --nocapture"]
    fn live_frame_rate_and_click_latency() {
        let chrome = discover_chrome().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let html = r#"<!doctype html><style>@keyframes m{from{transform:translateX(0)}to{transform:translateX(400px)}}#anim{width:80px;height:80px;background:#f00;animation:m .4s linear infinite}</style><body style="height:3000px"><div id=anim></div><button style="position:absolute;left:100px;top:200px;width:200px;height:80px" onclick="document.title='CLICKED'">x</button></body>"#;
        let url = format!(
            "data:text/html;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(html)
        );
        let client = client_by_id("desktop").unwrap();
        let (session, events) = BrowserSession::spawn(
            client,
            url,
            chrome.path,
            true,
            dir.path().join("profile"),
        )
        .unwrap();

        let started = Instant::now();
        let mut frames = 0usize;
        let mut snapshots = 0usize;
        while started.elapsed() < Duration::from_secs(3) {
            match events.try_recv() {
                Ok(BrowserEvent::Frame(_)) => frames += 1,
                Ok(BrowserEvent::Snapshot(_)) => snapshots += 1,
                Ok(BrowserEvent::Unavailable(detail)) => panic!("browser unavailable: {detail}"),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        eprintln!(
            "full 1440 frames={frames} in 3.0s => {:.1} fps; snapshots={snapshots}",
            frames as f64 / 3.0
        );

        session
            .command(
                BrowserOp::Viewport {
                    width: 620,
                    height: 480,
                },
                Duration::from_secs(3),
            )
            .unwrap();
        session
            .command(
                BrowserOp::FrameSize {
                    width: 620,
                    height: 480,
                },
                Duration::from_secs(3),
            )
            .unwrap();
        let resized_at = Instant::now();
        let mut resized_frames = 0usize;
        while resized_at.elapsed() < Duration::from_secs(3) {
            match events.try_recv() {
                Ok(BrowserEvent::Frame(_)) => resized_frames += 1,
                Ok(BrowserEvent::Snapshot(_)) => {}
                Ok(BrowserEvent::Unavailable(detail)) => panic!("browser unavailable: {detail}"),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        eprintln!(
            "display 620x480 frames={resized_frames} in 3.0s => {:.1} fps",
            resized_frames as f64 / 3.0
        );

        let before = Instant::now();
        let click = session
            .command(
                BrowserOp::Click {
                    x: 200.0,
                    y: 240.0,
                },
                Duration::from_secs(3),
            )
            .unwrap();
        eprintln!(
            "click latency={:?} outcome={:?}",
            before.elapsed(),
            click
        );
        let state = session
            .command(BrowserOp::State, Duration::from_secs(3))
            .unwrap();
        eprintln!("state after click={state:?}");
        assert!(matches!(state, BrowserOutcome::State(s) if s.title == "CLICKED"));
    }
}

