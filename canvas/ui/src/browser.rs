//! Pure browser domain: emulated clients, URL policy, click mapping and paths.
//!
//! Nothing here launches or talks to Chromium; the live session lives in its
//! own module. These decisions are pure so they can be tested without a
//! display and shared by the host and the CLI.

use canvas_types::{TerminalId, WorkspaceId};
use std::ffi::OsStr;
use std::fmt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// One emulated device profile. Desktop profiles derive their user agent from
/// the running Chromium; touch profiles pin a realistic iOS or Android string
/// so sites serve their mobile layout. The width/height are the profile's
/// default card size and the initial viewport before a live card sends its
/// actual page rectangle; the card is the source of truth for layout.
#[derive(Clone, Copy, Debug)]
pub struct BrowserClient {
    pub id: &'static str,
    pub label: &'static str,
    pub width: u32,
    pub height: u32,
    pub device_scale_factor: f64,
    pub mobile: bool,
    pub user_agent: Option<&'static str>,
    pub accept_language: &'static str,
    pub platform: &'static str,
    pub locale: &'static str,
}

const ACCEPT_LANGUAGE: &str = "pt-BR,pt;q=0.9,en;q=0.8";
const LOCALE: &str = "pt-BR";

const DESKTOP: BrowserClient = BrowserClient {
    id: "desktop",
    label: "Computador",
    width: 1440,
    height: 900,
    device_scale_factor: 1.0,
    mobile: false,
    user_agent: None,
    accept_language: ACCEPT_LANGUAGE,
    platform: "Linux x86_64",
    locale: LOCALE,
};

const NOTEBOOK: BrowserClient = BrowserClient {
    id: "notebook",
    label: "Notebook",
    width: 1280,
    height: 800,
    device_scale_factor: 1.0,
    mobile: false,
    user_agent: None,
    accept_language: ACCEPT_LANGUAGE,
    platform: "Linux x86_64",
    locale: LOCALE,
};

const IPHONE_15_USER_AGENT: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";

const IPHONE_15: BrowserClient = BrowserClient {
    id: "iphone-15",
    label: "iPhone 15",
    width: 393,
    height: 852,
    device_scale_factor: 3.0,
    mobile: true,
    user_agent: Some(IPHONE_15_USER_AGENT),
    accept_language: ACCEPT_LANGUAGE,
    platform: "iPhone",
    locale: LOCALE,
};

const IPHONE_SE_USER_AGENT: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 15_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Mobile/15E148 Safari/604.1";

const IPHONE_SE: BrowserClient = BrowserClient {
    id: "iphone-se",
    label: "iPhone SE",
    width: 375,
    height: 667,
    device_scale_factor: 2.0,
    mobile: true,
    user_agent: Some(IPHONE_SE_USER_AGENT),
    accept_language: ACCEPT_LANGUAGE,
    platform: "iPhone",
    locale: LOCALE,
};

const PIXEL_8_USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36";

const PIXEL_8: BrowserClient = BrowserClient {
    id: "pixel-8",
    label: "Pixel 8",
    width: 412,
    height: 915,
    device_scale_factor: 2.625,
    mobile: true,
    user_agent: Some(PIXEL_8_USER_AGENT),
    accept_language: ACCEPT_LANGUAGE,
    platform: "Linux armv8l",
    locale: LOCALE,
};

const IPAD_MINI_USER_AGENT: &str = "Mozilla/5.0 (iPad; CPU OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";

const IPAD_MINI: BrowserClient = BrowserClient {
    id: "ipad-mini",
    label: "iPad mini",
    width: 744,
    height: 1133,
    device_scale_factor: 2.0,
    mobile: true,
    user_agent: Some(IPAD_MINI_USER_AGENT),
    accept_language: ACCEPT_LANGUAGE,
    platform: "iPad",
    locale: LOCALE,
};

/// Every selectable viewport, in menu order.
pub const BROWSER_CLIENTS: [BrowserClient; 6] =
    [DESKTOP, NOTEBOOK, IPHONE_15, IPHONE_SE, PIXEL_8, IPAD_MINI];

/// Look up a profile by its stored id.
pub fn client_by_id(id: &str) -> Option<&'static BrowserClient> {
    BROWSER_CLIENTS.iter().find(|client| client.id == id)
}

/// A stored id that no longer exists falls back to the desktop profile.
pub fn resolve_client(id: &str) -> &'static BrowserClient {
    client_by_id(id).unwrap_or(&DESKTOP)
}

/// Chromium identifies itself as `HeadlessChrome` in its default user agent;
/// sites that sniff it serve degraded pages, so desktop profiles present the
/// same string as a headed browser.
pub fn desktop_user_agent(headless_user_agent: &str) -> String {
    headless_user_agent
        .replace("HeadlessChrome", "Chrome")
        .replace("Headless", "")
}

/// Split `host:port` from the optional path/query/fragment after the port.
/// The port must be numeric, which is what distinguishes `localhost:3000`
/// from the scheme `javascript:`.
fn split_host_port(input: &str) -> Option<&str> {
    let (host, rest) = input.split_once(':')?;
    (!host.is_empty() && port_then_rest(rest)).then_some(host)
}

/// True when `rest` starts with a numeric port followed by an optional path,
/// query or fragment (the text after `host:` or after `[::1]:`).
fn port_then_rest(rest: &str) -> bool {
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    let tail = &rest[digits..];
    tail.is_empty() || tail.starts_with('/') || tail.starts_with('?') || tail.starts_with('#')
}

/// True when the suffix after an IPv6 literal is `:<digits>[path]`.
fn has_port_suffix(rest: &str) -> bool {
    rest.strip_prefix(':').is_some_and(port_then_rest)
}

/// A name a developer would type for an intranet or local server.
/// Local development servers speak plain HTTP; public hosts default to HTTPS.
fn scheme_for_host(host: &str) -> &'static str {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".local") || host == "127.0.0.1" || host == "::1" {
        "http"
    } else {
        "https"
    }
}

/// Normalize what a user (or agent) typed into a navigable URL.
///
/// Only web pages, the blank page and `data:` documents are reachable: local
/// files and script URLs are refused so a canvas card cannot read the disk.
/// A host with a numeric port is a host, not a scheme: `localhost:3000`,
/// `127.0.0.1:3000`, `[::1]:3000` and `*.local:3000` become `http://`, other
/// host:port pairs (and bare hosts) become `https://`.
pub fn normalize_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("url is empty".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower == "about:blank"
        || lower.starts_with("data:")
    {
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with('[') {
        if let Some(end) = trimmed.find(']') {
            let host = &trimmed[1..end];
            let after = &trimmed[end + 1..];
            let shaped = after.is_empty()
                || after.starts_with('/')
                || after.starts_with('?')
                || after.starts_with('#')
                || has_port_suffix(after);
            if shaped {
                return Ok(format!("{}://{trimmed}", scheme_for_host(host)));
            }
        }
        return Err(format!("url scheme not allowed: {trimmed}"));
    }
    // A numeric port is what distinguishes `localhost:3000` from the scheme
    // `javascript:`; any host:port is a host, not a scheme.
    if let Some(host) = split_host_port(trimmed) {
        return Ok(format!("{}://{trimmed}", scheme_for_host(host)));
    }
    if let Some(colon) = trimmed.find(':') {
        let scheme = &trimmed[..colon];
        let is_scheme = !scheme.is_empty()
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if is_scheme {
            return Err(format!("url scheme not allowed: {scheme}"));
        }
    }
    Ok(format!("{}://{trimmed}", scheme_for_host(trimmed)))
}

/// Percent-encode a Google query. Space is `+`; only the RFC 3986 unreserved
/// set survives, so quotes, accents and `&` cannot forge extra parameters.
fn encode_query(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(*byte as char)
            }
            b' ' => encoded.push('+'),
            _ => {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

/// The URL an omnibox entry should load. A bare word, a sentence with spaces
/// or anything that is not shaped like a host goes to Google; a URL, a bare
/// domain and a local host:port go straight to the site. This is the one
/// heuristic the human and the address bar share.
pub fn omnibox_target(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("url is empty".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower == "about:blank"
        || lower.starts_with("data:")
        || lower.starts_with("localhost:")
        || lower.starts_with("127.0.0.1:")
        || lower.starts_with("[::1]:")
    {
        return normalize_url(trimmed);
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Ok(format!(
            "https://www.google.com/search?q={}",
            encode_query(trimmed)
        ));
    }
    // A port is attached after the host; inspect only the host when deciding
    // whether this is a domain. A path, query or fragment starts the tail.
    let host_end = trimmed.find(['/', '?', '#']).unwrap_or(trimmed.len());
    let host = &trimmed[..host_end];
    let host = host.split_once(':').map_or(host, |(host, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            host
        } else {
            // A non-numeric colon is a scheme (`javascript:`) or a malformed
            // host; let normalize_url produce the precise refusal.
            return host;
        }
    });
    let is_local = host == "localhost"
        || host.ends_with(".local")
        || host == "127.0.0.1"
        || host == "::1"
        || host.starts_with('[');
    let is_domain = !host.is_empty()
        && (is_local || (host.contains('.') && !host.starts_with('.') && !host.ends_with('.')));
    if is_domain {
        normalize_url(trimmed)
    } else {
        Ok(format!(
            "https://www.google.com/search?q={}",
            encode_query(trimmed)
        ))
    }
}

/// Map a window-space click onto the client viewport, accounting for the
/// letterboxing the card applies when it paints the viewport with
/// `ObjectFit::Contain`.
///
/// `body` is the card body rectangle in window pixels, `viewport` is the
/// emulated page size in CSS px. Returns `None` when the click landed on the
/// card background outside the painted viewport.
pub fn fit_click(
    body: (f32, f32, f32, f32),
    viewport: (u32, u32),
    point: (f32, f32),
) -> Option<(f64, f64)> {
    let (left, top, body_w, body_h) = body;
    let (view_w, view_h) = viewport;
    if view_w == 0 || view_h == 0 || body_w <= 0.0 || body_h <= 0.0 {
        return None;
    }
    let view_w = view_w as f32;
    let view_h = view_h as f32;
    let scale = (body_w / view_w).min(body_h / view_h);
    let image_w = view_w * scale;
    let image_h = view_h * scale;
    let image_left = left + (body_w - image_w) / 2.0;
    let image_top = top + (body_h - image_h) / 2.0;
    let x = point.0 - image_left;
    let y = point.1 - image_top;
    if x < 0.0 || y < 0.0 || x > image_w || y > image_h {
        return None;
    }
    Some(((x / scale) as f64, (y / scale) as f64))
}

fn browser_root(base: &Path) -> PathBuf {
    base.join("auri").join("browser")
}

/// Directory holding one card's screenshots.
pub fn screenshot_dir(base: &Path, workspace: WorkspaceId, card: TerminalId) -> PathBuf {
    browser_root(base).join(format!("{workspace}-{card}"))
}

/// Screenshot file for one capture; `now_ms` keeps successive shots distinct.
pub fn screenshot_path(
    base: &Path,
    workspace: WorkspaceId,
    card: TerminalId,
    now_ms: u128,
) -> PathBuf {
    screenshot_dir(base, workspace, card).join(format!("shot-{now_ms}.png"))
}

/// Throwaway profile directory, unique per card launch because a Chromium
/// profile cannot be shared between live instances.
pub fn profile_dir(base: &Path, workspace: WorkspaceId, card: TerminalId, nonce: u128) -> PathBuf {
    browser_root(base).join(format!("{workspace}-{card}-{nonce}"))
}

fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|dir| !dir.as_os_str().is_empty())
}

/// Where per-running-instance data (screenshots, profiles) belongs.
pub fn runtime_base() -> PathBuf {
    env_dir("XDG_RUNTIME_DIR").unwrap_or_else(std::env::temp_dir)
}

/// Where per-user cached data belongs.
pub fn cache_base() -> PathBuf {
    env_dir("XDG_CACHE_HOME")
        .or_else(|| env_dir("HOME").map(|home| home.join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
}

/// A discovered Chromium executable and where it came from.
#[derive(Clone, Debug)]
pub struct ChromeBinary {
    pub path: PathBuf,
    pub source: &'static str,
}

/// Why no usable Chromium was found.
#[derive(Clone, Debug)]
pub struct ChromeUnavailable {
    /// Every path that was considered, in search order.
    pub searched: Vec<PathBuf>,
    pub detail: String,
}

impl fmt::Display for ChromeUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.detail)?;
        if !self.searched.is_empty() {
            write!(f, " (searched: ")?;
            for (index, path) in self.searched.iter().enumerate() {
                if index > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{}", path.display())?;
            }
            write!(f, ")")?;
        }
        Ok(())
    }
}

impl std::error::Error for ChromeUnavailable {}

const PATH_CHROME_NAMES: [&str; 6] = [
    "google-chrome-stable",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "brave-browser",
    "microsoft-edge",
];

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Chromium builds under the Playwright cache, newest version first.
fn playwright_candidates(home: &Path) -> Vec<PathBuf> {
    let root = home.join(".cache").join("ms-playwright");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut versions: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let version = name
                .to_str()?
                .strip_prefix("chromium-")?
                .parse::<u64>()
                .ok()?;
            Some((version, entry.path()))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    let mut candidates = Vec::new();
    for (_, dir) in versions {
        candidates.push(dir.join("chrome-linux64").join("chrome"));
        candidates.push(dir.join("chrome-linux").join("chrome"));
    }
    candidates
}

/// Find a Chromium executable from explicit inputs.
///
/// A set `AURI_CHROME` is authoritative: if it does not point at a usable
/// executable the search fails instead of silently running a different
/// browser.
pub fn discover_chrome_from(
    override_path: Option<&Path>,
    path_var: Option<&OsStr>,
    home: Option<&Path>,
) -> Result<ChromeBinary, ChromeUnavailable> {
    let mut searched = Vec::new();
    if let Some(path) = override_path {
        searched.push(path.to_path_buf());
        if is_executable(path) {
            return Ok(ChromeBinary {
                path: path.to_path_buf(),
                source: "AURI_CHROME",
            });
        }
        return Err(ChromeUnavailable {
            detail: format!(
                "AURI_CHROME is set to {} but it is not an executable file",
                path.display()
            ),
            searched,
        });
    }

    let mut path_candidates = Vec::new();
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            for name in PATH_CHROME_NAMES {
                let candidate = dir.join(name);
                searched.push(candidate.clone());
                if is_executable(&candidate) {
                    path_candidates.push(candidate);
                }
            }
        }
    }
    if let Some(path) = path_candidates.into_iter().next() {
        return Ok(ChromeBinary {
            path,
            source: "PATH",
        });
    }

    if let Some(home) = home {
        for candidate in playwright_candidates(home) {
            searched.push(candidate.clone());
            if is_executable(&candidate) {
                return Ok(ChromeBinary {
                    path: candidate,
                    source: "PLAYWRIGHT",
                });
            }
        }
    }

    Err(ChromeUnavailable {
        detail: "no Chromium executable found; set AURI_CHROME or install Chrome/Chromium"
            .to_string(),
        searched,
    })
}

/// Discover a browser from the process environment.
pub fn discover_chrome() -> Result<ChromeBinary, ChromeUnavailable> {
    let override_path = std::env::var_os("AURI_CHROME").map(PathBuf::from);
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    discover_chrome_from(override_path.as_deref(), path_var.as_deref(), home.as_deref())
}

/// Ask a browser binary for its version string, e.g. `Chromium 126.0.6478.0`.
///
/// `browser doctor` runs on the UI thread, so a wedged executable must not
/// freeze the app: wait at most half a second, then kill it and report no
/// version.
pub fn chrome_version(path: &Path) -> Option<String> {
    let mut child = std::process::Command::new(path)
        .arg("--version")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut stdout = String::new();
                let mut pipe = child.stdout.take()?;
                std::io::Read::read_to_string(&mut pipe, &mut stdout).ok()?;
                let version = stdout.trim().to_string();
                return (!version.is_empty()).then_some(version);
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ids_are_unique_and_mobile_profiles_are_touch() {
        let mut ids: Vec<_> = BROWSER_CLIENTS.iter().map(|c| c.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), BROWSER_CLIENTS.len());
        for client in &BROWSER_CLIENTS {
            assert!(!client.label.is_empty());
            assert!(client.width > 0 && client.height > 0);
            if client.mobile {
                assert!(client.user_agent.is_some(), "{} needs a mobile UA", client.id);
            }
        }
    }

    #[test]
    fn unknown_client_ids_fall_back_to_desktop() {
        assert_eq!(resolve_client("does-not-exist").id, "desktop");
        assert_eq!(resolve_client("pixel-8").id, "pixel-8");
    }

    #[test]
    fn desktop_user_agent_does_not_leak_headless() {
        let ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/158.0.0.0 Safari/537.36";
        let desktop = desktop_user_agent(ua);
        assert!(desktop.contains("Chrome/158.0.0.0"));
        assert!(!desktop.to_lowercase().contains("headless"));
    }

    #[test]
    fn normalize_url_adds_https_and_rejects_local_schemes() {
        assert_eq!(normalize_url("example.com").unwrap(), "https://example.com");
        assert_eq!(normalize_url("about:blank").unwrap(), "about:blank");
        assert_eq!(normalize_url("https://x").unwrap(), "https://x");
        assert!(normalize_url("javascript:alert(1)").is_err());
        assert!(normalize_url("file:///etc/passwd").is_err());
        assert!(normalize_url("file:").is_err());
        assert!(normalize_url("").is_err());
    }

    #[test]
    fn normalize_url_treats_host_port_as_a_host() {
        assert_eq!(
            normalize_url("localhost:3000").unwrap(),
            "http://localhost:3000"
        );
        assert_eq!(
            normalize_url("127.0.0.1:3000").unwrap(),
            "http://127.0.0.1:3000"
        );
        assert_eq!(
            normalize_url("example.com:8080").unwrap(),
            "https://example.com:8080"
        );
        assert_eq!(normalize_url("[::1]:3000").unwrap(), "http://[::1]:3000");
        assert_eq!(
            normalize_url("dev.local:8080/app").unwrap(),
            "http://dev.local:8080/app"
        );
        assert_eq!(normalize_url("localhost").unwrap(), "http://localhost");
        assert_eq!(normalize_url("[2001:db8::1]").unwrap(), "https://[2001:db8::1]");
        assert_eq!(
            normalize_url("myserver:8080").unwrap(),
            "https://myserver:8080"
        );
        assert!(normalize_url("javascript:").is_err());
    }

    #[test]
    fn omnibox_keeps_urls_and_sends_words_to_google() {
        assert_eq!(omnibox_target("example.com").unwrap(), "https://example.com");
        assert_eq!(
            omnibox_target("localhost:3000/app").unwrap(),
            "http://localhost:3000/app"
        );
        assert_eq!(
            omnibox_target("127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            omnibox_target("https://x.test/a?b=1").unwrap(),
            "https://x.test/a?b=1"
        );
        assert_eq!(
            omnibox_target("ferrugem linguagem").unwrap(),
            "https://www.google.com/search?q=ferrugem+linguagem"
        );
        assert_eq!(
            omnibox_target("como fazer café & pão?").unwrap(),
            "https://www.google.com/search?q=como+fazer+caf%C3%A9+%26+p%C3%A3o%3F"
        );
        assert!(omnibox_target("").is_err());
    }

    #[test]
    fn omnibox_does_not_turn_a_script_scheme_into_a_navigation() {
        let target = omnibox_target("javascript:alert(1)").unwrap();
        assert!(target.starts_with("https://www.google.com/search?q="));
        assert!(!target.contains("javascript:"));
    }

    #[test]
    fn click_maps_a_letterboxed_mobile_viewport() {
        let body = (0.0, 0.0, 960.0, 640.0);
        let point = fit_click(body, (393, 852), (480.0, 320.0)).unwrap();
        assert!((point.0 - 196.5).abs() < 1.0, "{point:?}");
        assert!((point.1 - 426.1).abs() < 1.0, "{point:?}");
        assert_eq!(fit_click(body, (393, 852), (10.0, 10.0)), None);
    }

    #[test]
    fn screenshot_and_profile_paths_stay_under_their_bases() {
        let base = std::path::Path::new("/run/user/1000");
        assert_eq!(
            screenshot_path(base, 2, 9, 42),
            std::path::PathBuf::from("/run/user/1000/auri/browser/2-9/shot-42.png")
        );
        assert!(profile_dir(base, 2, 9, 7).starts_with("/run/user/1000/auri/browser/2-9-7"));
    }

    #[test]
    fn chrome_version_reads_stdout_and_bounds_a_hung_binary() {
        let dir = tempfile::tempdir().unwrap();
        let write_script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
            std::fs::set_permissions(&path, perms).unwrap();
            path
        };

        let fast = write_script("fast-chrome", "#!/bin/sh\necho 'Chromium 126.0.6478.0'\n");
        assert_eq!(
            chrome_version(&fast).as_deref(),
            Some("Chromium 126.0.6478.0")
        );

        let hung = write_script("hung-chrome", "#!/bin/sh\nsleep 5\n");
        let started = std::time::Instant::now();
        assert_eq!(chrome_version(&hung), None);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "the version probe must not wait for a wedged binary: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn discovery_override_wins_and_never_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        let err = discover_chrome_from(
            Some(&missing),
            Some(std::ffi::OsStr::new("/nonexistent")),
            None,
        )
        .unwrap_err();
        assert!(err.detail.contains("AURI_CHROME"));
    }

    #[test]
    fn discovery_finds_a_playwright_cache_binary() {
        let dir = tempfile::tempdir().unwrap();
        let chrome = dir
            .path()
            .join(".cache/ms-playwright/chromium-999/chrome-linux64/chrome");
        std::fs::create_dir_all(chrome.parent().unwrap()).unwrap();
        std::fs::write(&chrome, b"#!/bin/sh\n").unwrap();
        let mut perms = std::fs::metadata(&chrome).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&chrome, perms).unwrap();
        let found = discover_chrome_from(
            None,
            Some(std::ffi::OsStr::new("/nonexistent")),
            Some(dir.path()),
        )
        .unwrap();
        assert_eq!(found.path, chrome);
        assert_eq!(found.source, "PLAYWRIGHT");
    }
}
