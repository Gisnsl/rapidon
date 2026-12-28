//! rapidon-driver — RAPIDON's own W3C WebDriver server.
//!
//! Architecture, chosen deliberately:
//! - HTTP is hand-rolled on `std::net` (thread per connection,
//!   HTTP/1.1 keep-alive, Content-Length bodies). The API surface is
//!   small and fixed; pulling in hyper/axum would add a large
//!   dependency tree for no protocol benefit. Chunked request bodies
//!   are not accepted (Selenium and the RAPIDON SDK both send
//!   Content-Length).
//! - Every session owns a dedicated OS thread with a current-thread
//!   Tokio runtime, because the engine's page/V8 runtime is
//!   thread-affine (`!Send`). Commands reach the session thread over
//!   an mpsc channel. This gives real multi-session support with
//!   isolated cookie jars/storage per session, no `unsafe`.
//! - The driver is honest about identity: capabilities always answer
//!   `browserName: "rapidon"` with `rapidon:engine: "obscura"`, even
//!   when a Selenium client asked for "chrome" (accepted as a routing
//!   alias so stock Selenium Remote can connect; never claimed to be
//!   Chrome). Unsupported commands return W3C `unsupported operation`
//!   instead of fake success. See README for the endpoint table.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

mod address_space;
mod bidi;
mod cdp;
mod webauthn;

use base64::Engine as _;
use rapidon_engine::{
    redact_proxy_url, Browser, Cookie, DialogHandle, EngineConfig,
    EngineError, FindScope, FrameTarget, Geolocation, InterceptAction,
    BidiUrlPattern, InterceptRule, Page, PrintOptions, WaitStrategy,
    ELEMENT_KEY,
    FRAME_KEY,
    SHADOW_KEY,
    WINDOW_KEY,
};

/// Child browsing-context id for BiDi/classic frame references:
/// the top-level window handle plus the engine's stable
/// per-element context id. The same string is the BiDi context,
/// the classic WebFrame reference and the realm's context, so
/// references cross protocols without a translation table.
pub(crate) fn child_context_id(handle: &str, context_id: u32) -> String {
    format!("{handle}/frame-{context_id}")
}

/// Split a child context id into (top handle, context id).
pub(crate) fn parse_child_context_id(id: &str) -> Option<(&str, u32)> {
    let (handle, tail) = id.rsplit_once("/frame-")?;
    if handle.is_empty() || tail.is_empty() {
        return None;
    }
    tail.parse::<u32>().ok().map(|context| (handle, context))
}

/// Whether a context scope list addresses a window: empty
/// means all, a top handle or any of its child context ids
/// addresses the owning window.
pub(crate) fn context_scope_matches(contexts: &[String], handle: &str) -> bool {
    contexts.is_empty()
        || contexts.iter().any(|context| {
            context == handle
                || parse_child_context_id(context)
                    .is_some_and(|(owner, _)| owner == handle)
        })
}

/// One browsing context in the BiDi poll snapshot (top-level
/// windows and their child frames), diffed into
/// contextCreated/Destroyed + realmCreated/Destroyed events.
#[derive(Clone)]
struct BidiContextSnapshot {
    context: String,
    url: String,
    parent: Option<String>,
    user_context: String,
    client_window: String,
    planned_navigation: bool,
    planned_url: String,
    original_opener: Option<String>,
    /// Realm identity: engine frame id for children (changes per
    /// document), empty for top-level (navigation events own it).
    realm_key: String,
    /// Realm origin; opaque child documents (about:blank,
    /// srcdoc) inherit their creator's origin.
    origin: String,
}
use serde_json::{json, Value};

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// DevTools binding version advertised as `se:cdpVersion`
/// (round 7 task 6) and declared by `GET /json/version`.
/// Selenium 4.55 ships DevTools bindings v157/v158/v159
/// (+latest) and `import_devtools` falls back to v159 for any
/// unknown major, so 159 is the version whose bindings Selenium
/// already loads for this driver; advertising it makes that
/// selection exact instead of a fallback accident. This is a
/// binding-compatibility declaration, not a claim to be Chrome
/// 159: product identity stays `rapidon/<VERSION>`, and CDP
/// methods outside the implemented matrix return -32601.
pub(crate) const CDP_VERSION: &str = "159.0.0.0";

/// Host OS the driver binary runs on (round 8, Windows build): the
/// driver now ships for Linux, Android and Windows, so /status
/// `os.name`, the session capability `platformName` and the
/// platformName capability check report/accept the real host
/// instead of a hardcoded "linux". W3C platformName spelling:
/// "windows" / "linux" / "mac" / "android".
fn host_platform_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "mac",
        other => other,
    }
}
/// Session cap (round 5f): at least 50 concurrent sessions.
const MAX_SESSIONS: usize = 64;
/// Bounded session command queue (G9): a flooding client gets
/// an explicit error instead of unbounded memory growth.
const SESSION_QUEUE: usize = 64;
const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
/// Crash audit: request/header lines and header count are capped so a
/// client streaming an endless header cannot grow driver memory
/// without bound (previously `read_line` was unbounded). Generous
/// vs. any real WebDriver client (long URLs/tokens included).
const MAX_REQUEST_LINE_BYTES: u64 = 64 * 1024;
const MAX_HEADER_LINE_BYTES: u64 = 64 * 1024;
const MAX_HEADERS: usize = 256;

/// Human-readable message from a caught panic payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

// ---------------------------------------------------------------------
// Errors (W3C shape: {"value":{"error","message","stacktrace"}})
// ---------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct WdError {
    pub(crate) status: u16,
    pub(crate) error: &'static str,
    pub(crate) message: String,
    /// W3C error response `data` (e.g. `{"text": ...}` on
    /// `unexpected alert open`); omitted when `None`.
    pub(crate) data: Option<Value>,
}

impl WdError {
    fn new(status: u16, error: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            error,
            message: message.into(),
            data: None,
        }
    }
    /// `unexpected alert open` with the W3C `data: {"text": ...}`
    /// carrying the prompt's message.
    fn unexpected_alert(text: &str) -> Self {
        Self {
            status: 500,
            error: "unexpected alert open",
            message: format!(
                "a modal dialog is open: {text:?}; handle it via the \
                 alert endpoints"
            ),
            data: Some(json!({"text": text})),
        }
    }
    fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(400, "invalid argument", message)
    }
    fn session_not_created(message: impl Into<String>) -> Self {
        Self::new(500, "session not created", message)
    }
    fn invalid_session(id: &str) -> Self {
        Self::new(404, "invalid session id", format!("no such session: {id}"))
    }
    fn unknown_command(message: impl Into<String>) -> Self {
        Self::new(404, "unknown command", message)
    }
    fn unsupported(message: impl Into<String>) -> Self {
        Self::new(500, "unsupported operation", message)
    }
    fn body(&self) -> Value {
        let mut value = json!({
            "error": self.error,
            "message": self.message,
            "stacktrace": "",
        });
        if let Some(data) = &self.data {
            value["data"] = data.clone();
        }
        json!({"value": value})
    }
}

impl From<EngineError> for WdError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::InvalidArgument(m) => WdError::invalid_argument(m),
            EngineError::InvalidSelector(m) => WdError::new(400, "invalid selector", m),
            EngineError::NoSuchElement(m) => WdError::new(404, "no such element", m),
            EngineError::StaleElement(m) => {
                WdError::new(404, "stale element reference", m)
            }
            EngineError::NotInteractable(m) => {
                WdError::new(400, "element not interactable", m)
            }
            EngineError::InvalidElementState(m) => {
                WdError::new(400, "invalid element state", m)
            }
            EngineError::JavaScript(m) => WdError::new(500, "javascript error", m),
            EngineError::ScriptTimeout(m) => WdError::new(500, "script timeout", m),
            EngineError::Timeout(m) => WdError::new(500, "timeout", m),
            EngineError::Navigation(m) => WdError::new(500, "unknown error", m),
            EngineError::Unsupported(m) => WdError::unsupported(m),
            EngineError::NoSuchFrame(m) => WdError::new(404, "no such frame", m),
            EngineError::NoSuchWindow(m) => WdError::new(404, "no such window", m),
            EngineError::NoSuchAlert(m) => WdError::new(404, "no such alert", m),
            EngineError::NoSuchShadowRoot(m) => {
                WdError::new(404, "no such shadow root", m)
            }
            EngineError::MoveTargetOutOfBounds(m) => {
                WdError::new(500, "move target out of bounds", m)
            }
            EngineError::UnableToCaptureScreen(m) => {
                WdError::new(500, "unable to capture screen", m)
            }
            EngineError::Internal(m) => WdError::new(500, "unknown error", m),
        }
    }
}

type WdResult = Result<Value, WdError>;

// ---------------------------------------------------------------------
// Driver configuration (CLI)
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
struct DriverConfig {
    host: String,
    port: u16,
    allow_private_network: bool,
    /// Operator opt-in for `file://` navigation (round 7 task 4):
    /// sessions may read local files. Separate from
    /// `allow_private_network` (the SSRF gate); either flag
    /// enables file access, but `--allow-file-access` alone does
    /// not open private-network http.
    allow_file_access: bool,
    proxy: Option<String>,
    user_agent: Option<String>,
    /// Remote-connection auth token (I2): when set, every HTTP
    /// request and WebSocket upgrade except GET /status must
    /// carry `Authorization: Bearer <token>` (or
    /// `X-Rapidon-Token`). From --auth-token or
    /// RAPIDON_DRIVER_TOKEN; never logged.
    auth_token: Option<String>,
}

fn print_help() {
    println!(
        "rapidon-driver {VERSION} — RAPIDON W3C WebDriver server\n\
         \n\
         Usage: rapidon-driver [options]\n\
         \n\
         Options:\n\
         \x20 --host <addr>              Bind address (default 127.0.0.1)\n\
         \x20 --port <n>                 Port (default 4444)\n\
         \x20 --allow-private-network    Allow sessions to reach loopback/private\n\
         \x20                            addresses (SSRF guard off; local testing;\n\
         \x20                            also enables file://, see below)\n\
         \x20 --allow-file-access        Allow sessions to open file:// URLs\n\
         \x20                            (read-only local files; does not open\n\
         \x20                            private-network http)\n\
         \x20 --proxy <url>              Default proxy for sessions\n\
         \x20                            (http://, https://, socks5://)\n\
         \x20 --user-agent <ua>          Default User-Agent for sessions\n\
         \x20 --auth-token <token>       Require Authorization: Bearer <token>\n\
         \x20                            (or env RAPIDON_DRIVER_TOKEN)\n\
         \x20 --help                     This help\n\
         \x20 --version                  Print version\n\
         \n\
         Environment: OBSCURA_PROXY is used as the default proxy when\n\
         --proxy is not given."
    );
}

fn parse_args() -> Result<DriverConfig, String> {
    let mut config = DriverConfig {
        host: "127.0.0.1".to_string(),
        port: 4444,
        allow_private_network: false,
        allow_file_access: false,
        proxy: std::env::var("OBSCURA_PROXY").ok().filter(|s| !s.is_empty()),
        user_agent: None,
        auth_token: std::env::var("RAPIDON_DRIVER_TOKEN")
            .ok()
            .filter(|s| !s.is_empty()),
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let mut take_value = |name: &str| -> Result<String, String> {
            if let Some((_, value)) = arg.split_once('=') {
                return Ok(value.to_string());
            }
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("{name} requires a value"))
        };
        match arg.split('=').next().unwrap_or("") {
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            "--version" | "-V" => {
                println!("rapidon-driver {VERSION}");
                std::process::exit(0);
            }
            "--host" => config.host = take_value("--host")?,
            "--port" => {
                let value = take_value("--port")?;
                config.port = value
                    .parse()
                    .map_err(|_| format!("invalid --port value {value:?}"))?;
            }
            "--allow-private-network" => config.allow_private_network = true,
            "--allow-file-access" => config.allow_file_access = true,
            "--proxy" => config.proxy = Some(take_value("--proxy")?),
            "--user-agent" => config.user_agent = Some(take_value("--user-agent")?),
            "--auth-token" => {
                config.auth_token = Some(take_value("--auth-token")?)
            }
            other => return Err(format!("unknown argument {other:?} (see --help)")),
        }
        i += 1;
    }
    Ok(config)
}

// ---------------------------------------------------------------------
// Sessions: one dedicated thread each (engine page is !Send)
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Timeouts {
    implicit_ms: Option<u64>,
    page_load_ms: Option<u64>,
    script_ms: Option<u64>,
}

impl Default for Timeouts {
    fn default() -> Self {
        // W3C defaults.
        Self {
            implicit_ms: Some(0),
            page_load_ms: Some(300_000),
            script_ms: Some(30_000),
        }
    }
}

impl Timeouts {
    fn to_json(&self) -> Value {
        json!({
            "implicit": self.implicit_ms,
            "pageLoad": self.page_load_ms,
            "script": self.script_ms,
        })
    }

    /// W3C timeout values: null, or an integer in
    /// [0, 2^53-1] (2.0 is an integer, 2.5 is not). In a
    /// capabilities object an unknown timeout key is invalid
    /// argument; the Set Timeouts endpoint ignores unknown
    /// fields (both per WPT). Validation is atomic: nothing is
    /// applied when any entry is invalid.
    fn apply(&mut self, value: &Value, strict_unknown: bool) -> Result<(), WdError> {
        let obj = value
            .as_object()
            .ok_or_else(|| WdError::invalid_argument("timeouts must be an object"))?;
        let mut parsed: Vec<(&str, Option<u64>)> = Vec::new();
        for (key, v) in obj {
            if !matches!(key.as_str(), "implicit" | "pageLoad" | "script") {
                if strict_unknown {
                    return Err(WdError::invalid_argument(format!(
                        "unknown timeout {key:?}"
                    )));
                }
                continue;
            }
            let value = if v.is_null() {
                None
            } else {
                match json_integer(v) {
                    Some(n) if n >= 0 => Some(n as u64),
                    _ => {
                        return Err(WdError::invalid_argument(format!(
                            "timeout {key:?} must be null or an integer \
                             in [0, 9007199254740991]"
                        )))
                    }
                }
            };
            parsed.push((key.as_str(), value));
        }
        for (key, value) in parsed {
            match key {
                "implicit" => self.implicit_ms = value,
                "pageLoad" => self.page_load_ms = value,
                _ => self.script_ms = value,
            }
        }
        Ok(())
    }
}

enum Op {
    Navigate(String),
    GetUrl,
    Title,
    Source,
    Screenshot,
    Find {
        using: String,
        value: String,
        scope: FindScope,
        many: bool,
    },
    ActiveElement,
    ElementClick(String),
    ElementValue { id: String, text: String },
    ElementClear(String),
    ElementSubmit(String),
    ElementText(String),
    ElementAttribute { id: String, name: String },
    ElementProperty { id: String, name: String },
    ElementDisplayed(String),
    ElementEnabled(String),
    ElementSelected(String),
    ElementName(String),
    ElementRect(String),
    ElementCss { id: String, property: String },
    ExecuteSync { script: String, args: Value },
    ExecuteAsync { script: String, args: Value },
    GetCookies,
    GetCookie(String),
    AddCookie(Value),
    DeleteCookie(String),
    DeleteAllCookies,
    GetTimeouts,
    SetTimeouts(Value),
    WindowHandle,
    WindowHandles,
    GetWindowRect,
    SetWindowRect(Value),
    SwitchWindow(String),
    CloseWindow,
    Back,
    Forward,
    Refresh,
    AlertText,
    AlertAccept,
    AlertDismiss,
    AlertSendText(String),
    SwitchFrame(Value),
    ParentFrame,
    Actions(Value),
    ReleaseActions,
    Print(Value),
    ElementScreenshot(String),
    ShadowRoot(String),
    NewWindow(String),
    UploadFile(Value),
    CaptureRequests,
    CaptureResponses,
    CaptureHar,
    CaptureClear,
    // Round 4 emulation / interception / storage / downloads.
    GetEmulation,
    SetLocale(Value),
    SetTimezone(Value),
    GetGeolocation,
    SetGeolocation(Value),
    ClearGeolocation,
    GetMedia,
    SetMedia(Value),
    GetNetworkConditions,
    SetNetworkConditions(Value),
    GetInterception,
    SetInterception(Value),
    AddInterceptRule(Value),
    DeleteInterceptRule(String),
    ClearInterceptRules,
    GetInterceptLog,
    ClearInterceptLog,
    GetPermissions,
    SetPermission(Value),
    ClearPermissions,
    GetClipboard,
    SetClipboard(Value),
    StorageAll(String),
    StorageGet { kind: String, key: String },
    StorageSet { kind: String, body: Value },
    StorageRemove { kind: String, key: String },
    StorageClear(String),
    GetDownloads,
    ClearDownloads,
    WaitDownload(Value),
    DownloadFileContent(Value),
    // Round 5: virtual authenticator (real store + injected polyfill).
    AddAuthenticator(Value),
    RemoveAuthenticator(String),
    ListAuthenticators,
    AddCredential { authenticator_id: String, body: Value },
    GetCredentials(String),
    RemoveCredential { authenticator_id: String, credential_id: String },
    RemoveAllCredentials(String),
    SetUserVerified { authenticator_id: String, verified: bool },
    SetCredentialProperties {
        authenticator_id: String,
        credential_id: String,
        body: Value,
    },
    // Round 5: remaining Selenium/W3C classic endpoints.
    GetLog(String),
    LogTypes,
    ComputedLabel(String),
    ComputedRole(String),
    GetNetworkConnection,
    SetNetworkConnection(Value),
    GetOrientation,
    SetOrientation(Value),
    ContextHandles,
    CurrentContext,
    SwitchContext(String),
    FireSessionEvent(Value),
    FedCmUnsupported(String),
    // Global Privacy Control (W3C GPC webdriver extension).
    GetGpc,
    SetGpc(bool),
    // Round 5: WebDriver BiDi.
    BiDiContexts,
    BiDiWorkerRealms,
    BiDiNavigate { context: String, url: String },
    BiDiReload { context: String, ignore_cache: bool },
    BiDiTraverse { context: String, delta: i64 },
    BiDiActivate { context: String },
    BiDiCloseContext { context: String, prompt_unload: bool },
    BiDiHandleUserPrompt { accept: bool, user_text: Option<String> },
    BiDiScreenshot { context: String },
    BiDiPrint { context: String, options: Value },
    BiDiSetViewport { context: String, width: f64, height: f64 },
    BiDiEvaluate { context: String, script: String, args: Value, await_promise: bool },
    BiDiAddPreload { id: String, declaration: String, args: Value, contexts: Vec<String> },
    BiDiRemovePreload { id: String },
    BiDiPoll { after: u64 },
    BiDiEnableLog,
    BiDiActions { context: String, payload: Value },
    BiDiReleaseActions { context: String },
    // Round 5h: BiDi network interception / collectors / contexts.
    BiDiAddIntercept {
        phases: Vec<String>,
        patterns: Vec<BidiUrlPattern>,
        contexts: Vec<String>,
        user_contexts: Vec<String>,
    },
    BiDiRemoveIntercept { id: String },
    BiDiContinueRequest { params: Value },
    BiDiFailRequest { params: Value },
    BiDiProvideResponse { params: Value },
    BiDiContinueResponse { params: Value },
    BiDiContinueWithAuth { params: Value },
    BiDiSetCacheBehavior { bypass: bool, contexts: Vec<String>, user_contexts: Vec<String> },
    BiDiSetBypassCsp { bypass: bool, contexts: Vec<String>, user_contexts: Vec<String> },
    // Round 7 (BiDi task): emulation.setTouchOverride.
    BiDiSetTouchOverride { max_touch_points: Option<u32>, contexts: Vec<String>, user_contexts: Vec<String> },
    BiDiSetExtraHeaders { headers: Vec<(String, String)>, contexts: Vec<String> },
    BiDiAddDataCollector { params: Value },
    BiDiGetData { params: Value },
    BiDiDisownData { params: Value },
    BiDiRemoveDataCollector { id: String },
    BiDiCreateUserContext { params: Value },
    BiDiRemoveUserContext { id: String },
    BiDiGetUserContexts,
    // Round 100% (C1): BiDi storage partitions. action:
    // "get" | "set" | "deleteAll" | "deleteOne"; partition is the
    // raw BiDi partition descriptor (or Null); cookie is the
    // classic-shaped cookie for "set"/"deleteOne".
    BiDiStorage { action: String, partition: Value, cookie: Value },
    // Round 100% (C1): layered emulation overrides. kind:
    // "userAgent" | "clientHints" | "screen" | "geolocationError";
    // value Null resets the addressed layer.
    BiDiEmulationOverride { kind: String, value: Value, contexts: Vec<String>, user_contexts: Vec<String> },
    BiDiCreateContext { kind: String, user_context: String },
    SetDownloadBehavior { denied: bool, folder: Option<String> },
    // Round 5f: window state, fingerprint, CDP over same session.
    WindowMaximize,
    WindowMinimize,
    WindowFullscreen,
    Fingerprint,
    Cdp { method: String, params: Value },
    DeleteSession,
}

struct Command {
    op: Op,
    reply: mpsc::SyncSender<WdResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowState {
    Normal,
    Maximized,
    Minimized,
    Fullscreen,
}

struct Window {
    handle: String,
    page: Page,
    /// Browsing-context name (`window.open(url, name)`), for reuse.
    name: String,
    /// Opened by page script (window.close() may close it).
    script_opened: bool,
    /// Handle of the window that opened this one, if any
    /// (BiDi originalOpener).
    opener: Option<String>,
    /// Created with a navigation already planned (window.open
    /// or target=_blank with a non-about:blank URL): reported
    /// as hasPlannedNavigation in contextCreated.
    planned_navigation: bool,
    /// Headless window state (L8): viewport semantics, no OS
    /// window is faked. `restore_rect` is the normal viewport.
    state: WindowState,
    restore_rect: (f32, f32),
    /// BiDi user context owning this window ("default" or an
    /// isolated profile id, round 5h).
    user_context: String,
    /// network.setExtraHeaders for this window (round 100% C1:
    /// kept so client-hints headers merge instead of clobbering).
    extra_headers: std::collections::HashMap<String, String>,
    /// The current frame was removed from the document while
    /// selected (A3): classic commands that address the current
    /// browsing context fail `no such window` until the client
    /// switches to the top-level/parent frame or navigates.
    /// Top-level commands (navigate, title, rect, print, ...)
    /// keep working, per WPT closed_frame expectations.
    frame_closed: bool,
    /// First dead step (0-based) in `frame_path` when
    /// `frame_closed`: removing the selected frame leaves its
    /// parent switchable, removing an ancestor does not
    /// (switch_to_parent_frame semantics).
    frame_closed_depth: Option<usize>,
    /// Classic frame-switch path from the top document:
    /// (target as switched, engine browsing-context id after
    /// the switch; stable across frame navigations).
    /// Used to probe whether the selected frame is still in
    /// the document after a command that may have removed it
    /// (the engine keeps a removed frame's realm and stack, so
    /// no JS-visible state inside the frame distinguishes it).
    frame_path: Vec<(FrameTarget, Option<u32>)>,
    /// The current document has not yet received the window
    /// geometry getters (outerWidth/screenX/fullScreen/
    /// document.hidden/navigator.webdriver) for this window's
    /// state; applied by page hooks after navigation and
    /// lazily before the first script execution.
    geometry_dirty: bool,
}

/// Layered BiDi emulation override (round 100%, C1):
/// global < userContext < context; resetting a layer falls
/// back to the next one, per the emulation spec.
#[derive(Default)]
struct OverrideLayers {
    global: Option<Value>,
    user_contexts: HashMap<String, Value>,
    contexts: HashMap<String, Value>,
}

impl OverrideLayers {
    fn effective(&self, context: &str, user_context: &str) -> Option<Value> {
        self.contexts
            .get(context)
            .or_else(|| self.user_contexts.get(user_context))
            .or(self.global.as_ref())
            .cloned()
    }
}

/// One WebDriver session: a browser profile (shared cookie jar /
/// storage / capture) with one or more windows (pages). `current`
/// is `None` after closing the current window until the client
/// switches, per W3C; commands that need a window then fail with
/// `no such window` instead of silently picking another one.
/// State shared between the session thread and the HTTP layer.
/// Round 5 engine dialogs freeze page JS on the session thread, so
/// alert commands, BiDi event draining while a dialog is open, and
/// userPromptOpened/Closed recording must work off that thread.
struct SharedSession {
    dialogs: std::sync::Mutex<Option<DialogHandle>>,
    /// Engine interception state, for BiDi paused requests that
    /// must be continued off the session thread (round 5h): a
    /// paused navigation blocks that thread exactly like a modal
    /// dialog does.
    intercept: std::sync::Mutex<
        Option<std::sync::Arc<std::sync::Mutex<rapidon_engine::InterceptState>>>,
    >,
    prompt_accepted: std::sync::atomic::AtomicBool,
    prompt_recorded_open: std::sync::atomic::AtomicBool,
    current_context: Mutex<String>,
    /// Per-prompt-type unhandledPromptBehavior handlers
    /// (alert/confirm/prompt/beforeUnload/default), set once
    /// at session creation from the capability.
    prompt_handlers: Mutex<HashMap<String, String>>,
    /// Window handle that owns the currently open prompt
    /// (tab-modal): alert commands from another window see
    /// no such alert. Empty when no prompt is tracked.
    prompt_owner: Mutex<String>,
    /// Kind of the currently recorded prompt, so
    /// userPromptClosed carries the real type (beforeunload is
    /// not "alert").
    prompt_kind: Mutex<String>,
    prompt_user_text: Mutex<Option<String>>,
    /// Mirrors of session-thread state for the commands whose W3C
    /// algorithm has no user-prompt handling (get window
    /// handle(s), get/set timeouts): they must succeed while a
    /// prompt freezes the session thread, leaving it open. Synced
    /// by the session thread at every command boundary.
    window_handles: Mutex<Vec<String>>,
    timeouts: Mutex<Timeouts>,
    /// Commands queued/running on the session thread; BiDi event
    /// polling must not queue behind a navigation that a paused
    /// intercept is blocking (round 5h).
    pending_commands: std::sync::atomic::AtomicUsize,
    bidi_events: Mutex<Vec<Value>>,
    bidi_seq: std::sync::atomic::AtomicU64,
    /// Network events already emitted at intercept-pause
    /// time (context, url, method, request id, methods):
    /// the capture harvest must not re-emit them when the
    /// exchange completes, and reuses the paused request
    /// id so one request keeps one identity across events.
    paused_emitted: Mutex<
        Vec<(String, String, String, String, Vec<&'static str>)>,
    >,
}

impl SharedSession {
    fn new() -> Self {
        Self {
            dialogs: std::sync::Mutex::new(None),
            intercept: std::sync::Mutex::new(None),
            prompt_accepted: std::sync::atomic::AtomicBool::new(true),
            prompt_recorded_open: std::sync::atomic::AtomicBool::new(false),
            current_context: Mutex::new(String::new()),
            prompt_handlers: Mutex::new(HashMap::new()),
            prompt_owner: Mutex::new(String::new()),
            prompt_kind: Mutex::new(String::new()),
            prompt_user_text: Mutex::new(None),
            window_handles: Mutex::new(Vec::new()),
            timeouts: Mutex::new(Timeouts::default()),
            pending_commands: std::sync::atomic::AtomicUsize::new(0),
            bidi_events: Mutex::new(Vec::new()),
            bidi_seq: std::sync::atomic::AtomicU64::new(0),
            paused_emitted: Mutex::new(Vec::new()),
        }
    }
    fn dialog_handle(&self) -> Option<DialogHandle> {
        self.dialogs.lock().unwrap().clone()
    }
    fn intercept_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<rapidon_engine::InterceptState>>>
    {
        self.intercept.lock().unwrap().clone()
    }
    /// Drain paused-request notifications into BiDi
    /// network.beforeRequestSent events with isBlocked=true.
    /// Returns true when any request is currently paused.
    fn drain_paused_events(&self) -> bool {
        let Some(intercept) = self.intercept_state() else {
            return false;
        };
        let (events, paused) = {
            let mut guard = intercept.lock().unwrap();
            // Prune pauses whose request already died
            // (fetch aborted by its AbortController timer,
            // page closed): the resolver receiver is gone,
            // and a stale entry would report "paused"
            // forever, starving the event harvest
            // (round 9 verification:
            // phase_auth_required test_no_authentication
            // never saw responseCompleted after the
            // previous test's auth fetch aborted).
            guard
                .bidi_paused
                .retain(|_, paused| !paused.resolver.is_closed());
            (
                std::mem::take(&mut guard.bidi_paused_events),
                !guard.bidi_paused.is_empty(),
            )
        };
        let current_context =
            self.current_context.lock().unwrap().clone();
        for (
            request_id,
            url,
            method,
            headers,
            resource,
            body,
            intercepts,
            phase,
            response_status,
            response_headers,
            challenge,
            event_context,
            user_context,
        ) in events
        {
            // Exact owning context when the page was
            // registered; the current-context mirror is only
            // a fallback for unregistered pages.
            let context = if event_context.is_empty() {
                current_context.clone()
            } else {
                event_context
            };
            let destination = match resource
                .to_ascii_lowercase()
                .as_str()
            {
                "document" => "document",
                "script" => "script",
                "stylesheet" => "style",
                "image" => "image",
                "font" => "font",
                "iframe" => "iframe",
                _ => "",
            };
            let host = url
                .split("://")
                .nth(1)
                .unwrap_or("")
                .split(['/', ':', '?', '#'])
                .next()
                .unwrap_or("")
                .to_string();
            let mut cookies: Vec<Value> = Vec::new();
            for (name, value) in &headers {
                if name.eq_ignore_ascii_case("cookie") {
                    for pair in value.split(';') {
                        if let Some((cname, cvalue)) =
                            pair.trim().split_once('=')
                        {
                            cookies.push(json!({
                                "name": cname.trim(),
                                "value": {
                                    "type": "string",
                                    "value": cvalue.trim(),
                                },
                                "domain": host,
                                "path": "/",
                                "size": cname.trim().len()
                                    + cvalue.trim().len(),
                                "httpOnly": false,
                                "secure": url
                                    .starts_with("https://"),
                                "sameSite": "none",
                            }));
                        }
                    }
                }
            }
            let header_list: Vec<Value> = headers
                .iter()
                .map(|(name, value)| {
                    json!({"name": name,
                           "value": {"type": "string", "value": value}})
                })
                .collect();
            let event_method = match phase.as_str() {
                "responseStarted" => "network.responseStarted",
                "authRequired" => "network.authRequired",
                _ => "network.beforeRequestSent",
            };
            let mut params = json!({
                    "context": context,
                    "userContext": user_context,
                    "navigation": Value::Null,
                    "redirectCount": 0,
                    "request": {
                        "request": request_id,
                        "url": url.clone(),
                        "method": method,
                        "headers": header_list,
                        "cookies": cookies,
                        "headersSize": headers.iter()
                            .map(|(n, v)| n.len() + v.len() + 4)
                            .sum::<usize>(),
                        "bodySize": body.as_ref().map(|b| b.len()),
                        "timings": {
                            "timeOrigin": now_unix_ms(),
                            "requestTime": 0, "redirectStart": 0,
                            "redirectEnd": 0, "fetchStart": 0,
                            "dnsStart": 0, "dnsEnd": 0,
                            "connectStart": 0, "connectEnd": 0,
                            "tlsStart": 0, "tlsEnd": 0,
                            "requestStart": 0, "responseStart": 0,
                            "responseEnd": 0,
                        },
                        "destination": destination,
                        "initiatorType": Value::Null,
                        "initiator": {"type": "other"},
                    },
                    "timestamp": now_unix_ms(),
                    "isBlocked": true,
                    "intercepts": intercepts,
                });
            if phase != "beforeRequestSent" {
                let response_header_list: Vec<Value> = response_headers
                    .iter()
                    .map(|(name, value)| {
                        json!({"name": name,
                               "value": {"type": "string",
                                         "value": value}})
                    })
                    .collect();
                params["response"] = json!({
                    "url": url,
                    "protocol": "",
                    "status": response_status.unwrap_or(0),
                    "statusText": status_text(
                        response_status.unwrap_or(0),
                    ),
                    "fromCache": false,
                    "headers": response_header_list,
                    "mimeType": response_headers
                        .iter()
                        .find(|(name, _)| name
                            .eq_ignore_ascii_case("content-type"))
                        .map(|(_, value)| value
                            .split(';').next().unwrap_or("")
                            .trim().to_string())
                        .unwrap_or_default(),
                    "bytesReceived": 0,
                    "headersSize": 0,
                    "bodySize": Value::Null,
                    "content": {"size": 0},
                });
            }
            if phase == "authRequired" {
                let challenge_text =
                    challenge.clone().unwrap_or_default();
                let scheme = challenge_text
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let realm = challenge_text
                    .split(',')
                    .find_map(|part| {
                        let (key, value) = part.trim().split_once('=')?;
                        key.trim()
                            .eq_ignore_ascii_case("realm")
                            .then(|| {
                                value.trim().trim_matches('"').to_string()
                            })
                    })
                    .unwrap_or_default();
                params["authChallenges"] = json!([{
                    "scheme": scheme,
                    "realm": realm,
                }]);
            }
            // Spec event order: beforeRequestSent (and
            // responseStarted, for authRequired) precede the
            // blocked phase event, unblocked when no
            // intercept matches those phases. The capture
            // harvest only sees the exchange after it
            // completes, so emit them now and let the
            // harvest dedup (paused_emitted).
            let mut emitted: Vec<&'static str> = Vec::new();
            if phase != "beforeRequestSent" {
                let mut before = params.clone();
                if let Some(object) = before.as_object_mut() {
                    object.insert("isBlocked".to_string(), json!(false));
                    object.insert("intercepts".to_string(), json!([]));
                    object.remove("response");
                    object.remove("authChallenges");
                }
                self.record_bidi_event(
                    "network.beforeRequestSent",
                    before,
                );
                emitted.push("network.beforeRequestSent");
            }
            if phase == "authRequired" {
                let mut started = params.clone();
                if let Some(object) = started.as_object_mut() {
                    object.insert("isBlocked".to_string(), json!(false));
                    object.insert("intercepts".to_string(), json!([]));
                    object.remove("authChallenges");
                }
                self.record_bidi_event(
                    "network.responseStarted",
                    started,
                );
                emitted.push("network.responseStarted");
            }
            emitted.push(event_method);
            self.paused_emitted.lock().unwrap().push((
                params
                    .get("context")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                params
                    .pointer("/request/url")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                params
                    .pointer("/request/method")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                params
                    .pointer("/request/request")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                emitted,
            ));
            self.record_bidi_event(event_method, params);
        }
        paused
    }
    /// Release paused intercept requests off the session
    /// thread: a new navigation supersedes a navigation still
    /// blocked on an intercept (browsers abort the old one;
    /// queueing behind it deadlocks until the 120s safety
    /// timeout — the removeIntercept teardown hang), and
    /// session deletion must never queue behind a paused
    /// request (leaked sessions/threads accumulated over
    /// hundreds of WPT cases). `document_only` limits the
    /// release to navigation requests so a paused fetch is
    /// not disturbed by an unrelated navigation command.
    fn release_paused_requests(&self, document_only: bool) -> usize {
        let Some(intercept) = self.intercept_state() else {
            return 0;
        };
        let released: Vec<_> = {
            let mut guard = intercept.lock().unwrap();
            let ids: Vec<String> = guard
                .bidi_paused
                .iter()
                .filter(|(_, paused)| {
                    !document_only
                        || paused
                            .resource_type
                            .eq_ignore_ascii_case("document")
                })
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter()
                .filter_map(|id| guard.bidi_paused.remove(id))
                .collect()
        };
        let count = released.len();
        for paused in released {
            let resolution = if paused.phase == "authRequired" {
                rapidon_engine::InterceptResolution::CancelAuth
            } else {
                rapidon_engine::InterceptResolution::Fail {
                    reason: "Aborted".to_string(),
                }
            };
            let _ = paused.resolver.send(resolution);
        }
        count
    }
    fn record_bidi_event(&self, method: &str, params: Value) {
        let seq = self
            .bidi_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let mut events = self.bidi_events.lock().unwrap();
        events.push(json!({"seq": seq, "method": method, "params": params}));
        if events.len() > 1000 {
            let excess = events.len() - 1000;
            events.drain(..excess);
        }
    }
    fn drain_bidi_events(&self, after: u64) -> Value {
        let events = self.bidi_events.lock().unwrap();
        let fresh: Vec<Value> = events
            .iter()
            .filter(|e| e.get("seq").and_then(|v| v.as_u64()).unwrap_or(0) > after)
            .cloned()
            .collect();
        json!({
            "seq": self.bidi_seq.load(std::sync::atomic::Ordering::SeqCst),
            "events": fresh,
        })
    }
    /// Record userPromptOpened once per dialog, whichever path
    /// (command early-return or BiDi poll) sees it first.
    fn record_prompt_opened(
        &self,
        kind: &str,
        message: &str,
        default_value: &str,
        owner: &str,
    ) {
        if !self
            .prompt_recorded_open
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let context = if owner.is_empty() {
                self.current_context.lock().unwrap().clone()
            } else {
                owner.to_string()
            };
            // Tab-modal: the prompt belongs to the context
            // that raised it.
            let mut prompt_owner = self.prompt_owner.lock().unwrap();
            if prompt_owner.is_empty() {
                *prompt_owner = context.clone();
            }
            drop(prompt_owner);
            *self.prompt_user_text.lock().unwrap() = None;
            *self.prompt_kind.lock().unwrap() = kind.to_string();
            // Effective handler: per-type entry, then "default",
            // then the BiDi default (dismiss; beforeunload only
            // stays pending under an explicit "ignore"). Notify
            // variants report their base handler.
            let handler = {
                let handlers = self.prompt_handlers.lock().unwrap();
                let key = if kind == "beforeunload" {
                    "beforeUnload"
                } else {
                    kind
                };
                handlers
                    .get(key)
                    .or_else(|| handlers.get("default"))
                    .map(|h| {
                        h.strip_suffix(" and notify")
                            .unwrap_or(h)
                            .to_string()
                    })
                    .unwrap_or_else(|| {
                        if kind == "beforeunload" {
                            "ignore".to_string()
                        } else {
                            "dismiss".to_string()
                        }
                    })
            };
            let mut params = json!({"context": context, "type": kind,
                       "message": message, "handler": handler});
            if kind == "prompt" {
                params["defaultValue"] = json!(default_value);
            }
            self.record_bidi_event(
                "browsingContext.userPromptOpened",
                params,
            );
        }
    }

    /// Drain auto-handled dialog lifecycle entries from the
    /// engine (beforeunload accept/dismiss and BiDi
    /// userPromptHandler auto-handle never stay pending, so no
    /// poll could observe them) into BiDi prompt events.
    fn drain_dialog_log(&self) {
        let Some(dialogs) = self.dialog_handle() else {
            return;
        };
        for entry in dialogs.take_event_log() {
            let context = if entry.owner.is_empty() {
                self.current_context.lock().unwrap().clone()
            } else {
                entry.owner.clone()
            };
            if entry.opened {
                self.record_bidi_event(
                    "browsingContext.userPromptOpened",
                    json!({"context": context, "type": entry.kind,
                           "message": entry.message,
                           "handler": entry.handler}),
                );
            } else {
                let params = json!({"context": context,
                    "type": entry.kind, "accepted": entry.accepted});
                self.record_bidi_event(
                    "browsingContext.userPromptClosed",
                    params,
                );
            }
        }
    }
    fn record_prompt_closed(&self, accepted: bool) {
        self.prompt_accepted
            .store(accepted, std::sync::atomic::Ordering::SeqCst);
        let owner = std::mem::take(&mut *self.prompt_owner.lock().unwrap());
        let user_text = self.prompt_user_text.lock().unwrap().take();
        if self
            .prompt_recorded_open
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            let context = if owner.is_empty() {
                self.current_context.lock().unwrap().clone()
            } else {
                owner
            };
            let kind = self.prompt_kind.lock().unwrap().clone();
            let mut params = json!({
                "context": context,
                "type": if kind.is_empty() { "alert" } else { &kind },
                "accepted": accepted,
            });
            if accepted && kind == "prompt" {
                if let Some(text) = user_text {
                    params["userText"] = json!(text);
                }
            }
            self.record_bidi_event(
                "browsingContext.userPromptClosed",
                params,
            );
        }
    }
}

struct Session {
    browser: Browser,
    shared: Arc<SharedSession>,
    windows: Vec<Window>,
    current: Option<usize>,
    session_id: String,
    next_window: u64,
    /// Classic execute-script promise tokens (driver-side
    /// promise awaiting for execute/sync).
    next_promise: u64,
    timeouts: Timeouts,
    wait_strategy: WaitStrategy,
    capture_enabled: bool,
    strict_file_interactability: bool,
    /// WindowProxy id (from an opener page) -> real window handle.
    proxy_handles: HashMap<String, String>,
    download_dir: std::path::PathBuf,
    downloads: Vec<DownloadRecord>,
    /// Last capture entry id scanned for Content-Disposition
    /// downloads, so each attachment is saved once.
    download_scan_cursor: u64,
    // Round 5 state.
    authenticators: Arc<Mutex<Vec<webauthn::Authenticator>>>,
    next_authenticator: u64,
    preload_scripts: Vec<PreloadScript>,
    /// Layered BiDi emulation overrides by kind (round 100% C1):
    /// "userAgent" | "clientHints" | "screen" | "geolocationError".
    emulation_overrides: HashMap<String, OverrideLayers>,
    log_hook_enabled: bool,
    browser_log: Vec<Value>,
    session_events: Vec<Value>,
    bidi_context_snapshot: Vec<BidiContextSnapshot>,
    /// Child-context navigation event state: context ->
    /// "started:<url>" / "failed:<url>" already reported, so
    /// navigationStarted/navigationFailed fire once per
    /// planned navigation.
    bidi_child_nav: HashMap<String, String>,
    bidi_child_nav_since: HashMap<String, u64>,
    /// Worker realms tracked from the preload hook
    /// (dedicated/shared/service workers): records carry the
    /// BiDi fields plus _context/_localId bookkeeping.
    bidi_worker_realms: Vec<Value>,
    next_worker_realm: u64,
    /// Last worker/history queue drain (throttled: the JS
    /// evaluation per window on every 50ms poll saturated
    /// the session thread as windows accumulated, starving
    /// event delivery after ~50 WPT tests).
    last_queue_drain: Option<std::time::Instant>,
    /// Context -> URL whose diff event is suppressed because
    /// a queued pushState/replaceState already reported
    /// historyUpdated for it.
    bidi_history_suppress: HashMap<String, String>,
    /// Context -> navigation id that created its document
    /// (document.open/close re-fires load with this id).
    bidi_last_navigation: HashMap<String, String>,
    /// Capture-store identity -> last harvested entry id.
    /// One store per user-context profile (round 9: only
    /// windows[0]'s store was harvested, so user-context
    /// network events never arrived).
    bidi_capture_cursor: HashMap<usize, u64>,
    downloads_denied: bool,
    driver_base: String,
    bidi_download_cursor: usize,
    /// Emulated screen (E6); maximize/fullscreen fill it.
    screen: (f32, f32),
    /// CDP DOM nodeId -> engine element id (round 5f).
    cdp_nodes: HashMap<i64, String>,
    /// CDP backendNodeId -> page-stored objectId (round 5m:
    /// DOM.describeNode/resolveNode for Puppeteer adoptHandle).
    cdp_backend_nodes: HashMap<i64, String>,
    cdp_next_node: i64,
    /// CDP IO stream handles -> bytes (printToPDF stream etc).
    cdp_streams: HashMap<String, Vec<u8>>,
    /// Storage.setQuotaForOrigin overrides (round 5k).
    cdp_storage_quotas: HashMap<String, f64>,
    cdp_next_stream: u64,
    /// CDP execution contexts (round 5h): isolated world names
    /// clients created (Playwright utility world), the context id
    /// sequence, and objectId -> held value (element marker or
    /// JSON) for Runtime.callFunctionOn/getProperties.
    cdp_worlds: Vec<String>,
    cdp_context_seq: u64,
    cdp_objects: HashMap<String, Value>,
    cdp_next_object: u64,
    /// BiDi data collectors (round 5h): id -> params + disowned
    /// request ids.
    bidi_collectors: Vec<Value>,
    next_collector: u64,
    /// BiDi user contexts (round 5h): id -> isolated browser.
    user_contexts: HashMap<String, Browser>,
    next_user_context: u64,
    /// True when download_dir is driver-created temp (I5):
    /// removed on session delete/shutdown.
    download_dir_owned: bool,
    /// CDP browser-context session (round 6a, H6): closing the
    /// last page does not end the session — a browser context
    /// lives with zero pages until disposed, unlike a classic
    /// WebDriver session whose last-window close ends it.
    cdp_browser_context: bool,
    /// Classic reference resolution (A3): element/shadow ids
    /// this session issued, keyed by (window handle, id) with
    /// the frame they were issued in. An id not known in the
    /// current window+frame is no such element / no such
    /// shadow root; a known id whose node detached is stale /
    /// detached shadow root (reported by the engine).
    known_elements: HashMap<(String, String), Option<u32>>,
    known_shadows: HashMap<(String, String), Option<u32>>,
    /// Classic reference translation (A3): engine element ids
    /// (`el-N`) are only unique per page, so the same id is
    /// issued in several windows. Classic clients see
    /// session-unique ids; this maps classic id ->
    /// (is_element, window handle, frame, engine id) and back.
    classic_refs: HashMap<String, (bool, String, Option<u32>, String)>,
    classic_ref_by_engine:
        HashMap<(bool, String, Option<u32>, String), String>,
    next_classic_ref: u64,
    /// Global Privacy Control state for this session: when
    /// true, every window sends `Sec-GPC: 1` (the real GPC
    /// signal) via the extra-headers surface.
    gpc: bool,
    /// Window positions set via Set Window Rect, by handle
    /// (headless: recorded and reported, no OS window moved).
    window_positions: HashMap<String, (i64, i64)>,
    /// WebAuthn credential properties set via the props
    /// endpoint (backupEligibility/backupState/signCount
    /// override), keyed by (authenticator id, credential id
    /// base64url); merged into Get Credentials responses.
    credential_properties: HashMap<(String, String), Value>,
}

struct PreloadScript {
    id: String,
    declaration: String,
    args: Value,
    contexts: Vec<String>,
}

const MAX_WINDOWS: usize = 16;

/// Sec-CH-UA* wire headers for a client-hints override
/// (round 100%, C1: userAgentClientHints.setClientHintsOverride).
fn client_hints_headers(
    hints: &Value,
) -> Vec<(String, String)> {
    let brand_list = |key: &str| -> Option<String> {
        let items = hints.get(key)?.as_array()?;
        let parts: Vec<String> = items
            .iter()
            .filter_map(|item| {
                Some(format!(
                    "\"{}\";v=\"{}\"",
                    item.get("brand")?.as_str()?,
                    item.get("version")?.as_str()?
                ))
            })
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(", "))
        }
    };
    let quoted = |key: &str| -> Option<String> {
        hints
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| format!("\"{s}\""))
    };
    let boolean = |key: &str| -> Option<String> {
        hints
            .get(key)
            .and_then(|v| v.as_bool())
            .map(|b| if b { "?1" } else { "?0" }.to_string())
    };
    [
        ("Sec-CH-UA", brand_list("brands")),
        ("Sec-CH-UA-Full-Version-List", brand_list("fullVersionList")),
        ("Sec-CH-UA-Mobile", boolean("mobile")),
        ("Sec-CH-UA-Platform", quoted("platform")),
        ("Sec-CH-UA-Platform-Version", quoted("platformVersion")),
        ("Sec-CH-UA-Arch", quoted("architecture")),
        ("Sec-CH-UA-Bitness", quoted("bitness")),
        ("Sec-CH-UA-Model", quoted("model")),
        ("Sec-CH-UA-WoW64", boolean("wow64")),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.map(|v| (name.to_string(), v)))
    .collect()
}

fn cookie_to_json(cookie: &Cookie) -> Value {
    let mut obj = json!({
        "name": cookie.name,
        "value": cookie.value,
        "path": cookie.path,
        "domain": cookie.domain,
        "secure": cookie.secure,
        "httpOnly": cookie.http_only,
    });
    if let Some(expiry) = cookie.expiry {
        obj["expiry"] = json!(expiry);
    }
    // W3C cookie serialization always carries sameSite; a
    // cookie set without the attribute serializes as "None"
    // (the jar still enforces Lax-by-default sending rules).
    let normalized = match cookie
        .same_site
        .as_deref()
        .map(|v| v.to_lowercase())
        .as_deref()
    {
        Some("lax") => "Lax",
        Some("strict") => "Strict",
        _ => "None",
    };
    obj["sameSite"] = json!(normalized);
    obj
}

#[derive(Debug, Clone)]
struct DownloadRecord {
    /// Owning browsing context (BiDi download events).
    context: String,
    filename: String,
    path: String,
    url: String,
    size: u64,
    state: String,
    error: Option<String>,
    at_unix_ms: u64,
}

impl DownloadRecord {
    fn to_json(&self) -> Value {
        json!({
            "filename": self.filename,
            "path": self.path,
            "url": self.url,
            "size": self.size,
            "state": self.state,
            "error": self.error,
            "atUnixMs": self.at_unix_ms,
        })
    }
}

/// Create a private temp directory (I5): unique name, owner-only
/// on Unix, `create_dir` (never follows a pre-planted symlink at
/// a predictable path; retries with a new suffix on collision).
fn secure_temp_dir(prefix: &str) -> std::io::Result<std::path::PathBuf> {
    let base = std::env::temp_dir();
    for attempt in 0..100u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = base.join(format!(
            "{prefix}-{}-{nanos:x}-{attempt}",
            std::process::id()
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "cannot allocate a private temp directory",
    ))
}

/// Write a file with create-new semantics (I5): never follows a
/// symlink or truncates an existing file; owner-only on Unix.
fn write_file_create_new(
    path: &std::path::Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

/// Resolve a BiDi paused request off the session thread.
fn resolve_paused_request(
    shared: &SharedSession,
    op: &Op,
    params: &Value,
) -> WdResult {
    use rapidon_engine::InterceptResolution;
    let request_id = params
        .get("request")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let Some(intercept) = shared.intercept_state() else {
        return Err(WdError::invalid_argument("no interception state"));
    };
    let paused = {
        let mut guard = intercept.lock().unwrap();
        guard.bidi_paused.remove(&request_id)
    };
    let Some(paused) = paused else {
        return Err(WdError::invalid_argument(format!(
            "no such paused request {request_id:?}"
        )));
    };
    let header_map = |value: Option<&Value>| -> Option<std::collections::HashMap<String, String>> {
        value.and_then(|v| v.as_array()).map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item.get("name")?.as_str()?.to_string();
                    let value = item
                        .get("value")
                        .and_then(|v| v.get("value"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    Some((name, value))
                })
                .collect()
        })
    };
    let body_bytes = |value: Option<&Value>| -> Option<Vec<u8>> {
        let value = value?;
        match value.get("type").and_then(|v| v.as_str()) {
            Some("base64") => value
                .get("value")
                .and_then(|v| v.as_str())
                .and_then(|text| {
                    base64::engine::general_purpose::STANDARD
                        .decode(text)
                        .ok()
                }),
            _ => value
                .get("value")
                .and_then(|v| v.as_str())
                .map(|text| text.as_bytes().to_vec()),
        }
    };
    // Serialize BiDi SetCookieHeader values into Set-Cookie
    // header values (attributes preserved; several cookies
    // join into one header value, the only shape the engine
    // header map carries).
    let cookie_headers = |params: &Value| -> Vec<String> {
        let mut out = Vec::new();
        if let Some(cookies) =
            params.get("cookies").and_then(|v| v.as_array())
        {
            for cookie in cookies {
                let (Some(name), Some(value)) = (
                    cookie.get("name").and_then(|v| v.as_str()),
                    cookie
                        .get("value")
                        .and_then(|v| v.get("value"))
                        .and_then(|v| v.as_str()),
                ) else {
                    continue;
                };
                let mut text = format!("{name}={value}");
                if let Some(path) =
                    cookie.get("path").and_then(|v| v.as_str())
                {
                    text.push_str(&format!(";Path={path}"));
                }
                if let Some(domain) =
                    cookie.get("domain").and_then(|v| v.as_str())
                {
                    text.push_str(&format!(";Domain={domain}"));
                }
                if cookie.get("secure").and_then(|v| v.as_bool())
                    == Some(true)
                {
                    text.push_str(";Secure");
                }
                if cookie.get("httpOnly").and_then(|v| v.as_bool())
                    == Some(true)
                {
                    text.push_str(";HttpOnly");
                }
                if let Some(same_site) =
                    cookie.get("sameSite").and_then(|v| v.as_str())
                {
                    let spelled = match same_site {
                        "strict" => "Strict",
                        "lax" => "Lax",
                        _ => "None",
                    };
                    text.push_str(&format!(";SameSite={spelled}"));
                }
                if let Some(max_age) =
                    cookie.get("maxAge").and_then(|v| v.as_i64())
                {
                    text.push_str(&format!(";Max-Age={max_age}"));
                }
                if let Some(expires) =
                    cookie.get("expires").and_then(|v| v.as_str())
                {
                    text.push_str(&format!(";Expires={expires}"));
                }
                out.push(text);
            }
        }
        out
    };
    let apply_cookies =
        |headers: &mut std::collections::HashMap<String, String>,
         params: &Value| {
            let cookies = cookie_headers(params);
            if !cookies.is_empty() {
                let joined = cookies.join(", ");
                match headers
                    .iter_mut()
                    .find(|(name, _)| {
                        name.eq_ignore_ascii_case("set-cookie")
                    })
                    .map(|(_, value)| value)
                {
                    Some(existing) => {
                        existing.push_str(", ");
                        existing.push_str(&joined);
                    }
                    None => {
                        headers
                            .insert("set-cookie".to_string(), joined);
                    }
                }
            }
        };
    let resolution = match op {
        Op::BiDiContinueRequest { .. } => InterceptResolution::Continue {
            url: params
                .get("url")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            method: params
                .get("method")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            headers: header_map(params.get("headers")),
            body: body_bytes(params.get("body")),
        },
        Op::BiDiFailRequest { .. } => InterceptResolution::Fail {
            reason: "Aborted".to_string(),
        },
        Op::BiDiProvideResponse { .. } => {
            // At authRequired with no response supplied, the
            // challenge is answered with no credentials and
            // the server re-challenges (another authRequired
            // event), per WPT provide_response/request.
            let supplied = params.get("statusCode").is_some()
                || params.get("body").is_some()
                || params.get("headers").is_some()
                || params.get("cookies").is_some()
                || params.get("reasonPhrase").is_some();
            if paused.phase == "authRequired" && !supplied {
                InterceptResolution::ContinueWithAuth {
                    username: String::new(),
                    password: String::new(),
                }
            } else {
                let body =
                    body_bytes(params.get("body")).unwrap_or_default();
                let mut headers = header_map(params.get("headers"))
                    .unwrap_or_default();
                apply_cookies(&mut headers, params);
                InterceptResolution::Fulfill {
                    status: params
                        .get("statusCode")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(200) as u16,
                    headers,
                    body: String::from_utf8_lossy(&body).into_owned(),
                    body_base64:
                        base64::engine::general_purpose::STANDARD
                            .encode(&body),
                }
            }
        }
        Op::BiDiContinueResponse { .. } => {
            // At authRequired, continueResponse carries the
            // credentials for the challenge (WPT
            // continue_response/credentials).
            if paused.phase == "authRequired" {
                let credentials = params.get("credentials");
                InterceptResolution::ContinueWithAuth {
                    username: credentials
                        .and_then(|c| c.get("username"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
password: credentials
                        .and_then(|c| c.get("password"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                }
            } else {
                let mut headers = header_map(params.get("headers"));
                if !cookie_headers(params).is_empty() {
                    // Cookies replace/extend the response
                    // headers; when no headers were supplied
                    // the original response headers must be
                    // kept, so start from them.
                    let map = headers.get_or_insert_with(|| {
                        paused.response_headers.clone()
                    });
                    apply_cookies(map, params);
                }
                InterceptResolution::ContinueResponse {
                    status: params
                        .get("statusCode")
                        .and_then(|v| v.as_u64())
                        .map(|code| code as u16),
                    headers,
                }
            }
        }
        Op::BiDiContinueWithAuth { .. } => {
            match params.get("action").and_then(|v| v.as_str()) {
                Some("cancel") => InterceptResolution::CancelAuth,
                _ => {
                    let credentials = params.get("credentials");
                    InterceptResolution::ContinueWithAuth {
                        username: credentials
                            .and_then(|c| c.get("username"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        password: credentials
                            .and_then(|c| c.get("password"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    }
                }
            }
        }
        _ => unreachable!(),
    };
    // Synthetic completion events: an intercepted request
    // never reaches the capture store, so without these the
    // responseStarted/responseCompleted/fetchError the spec
    // requires after provideResponse/continueResponse/
    // failRequest would never fire (WPT provide_response/
    // cookies, fail_request/request).
    {
        let host = paused
            .url
            .split("://")
            .nth(1)
            .unwrap_or("")
            .split(['/', ':', '?', '#'])
            .next()
            .unwrap_or("")
            .to_string();
        let mut request_cookies: Vec<Value> = Vec::new();
        for (name, value) in &paused.headers {
            if name.eq_ignore_ascii_case("cookie") {
                for pair in value.split(';') {
                    if let Some((cname, cvalue)) =
                        pair.trim().split_once('=')
                    {
                        request_cookies.push(json!({
                            "name": cname.trim(),
                            "value": {"type": "string",
                                      "value": cvalue.trim()},
                            "domain": host,
                            "path": "/",
                            "size": cname.trim().len()
                                + cvalue.trim().len(),
                            "httpOnly": false,
                            "secure": paused.url
                                .starts_with("https://"),
                            "sameSite": "none",
                        }));
                    }
                }
            }
        }
        let request_json = json!({
            "request": request_id,
            "url": paused.url,
            "method": paused.method,
            "headers": paused.headers.iter().map(|(name, value)| {
                json!({"name": name,
                       "value": {"type": "string", "value": value}})
            }).collect::<Vec<_>>(),
            "cookies": request_cookies,
            "headersSize": paused.headers.iter()
                .map(|(n, v)| n.len() + v.len() + 4)
                .sum::<usize>(),
            "bodySize": paused.body.as_ref().map(|b| b.len()),
            "timings": {
                "timeOrigin": now_unix_ms(),
                "requestTime": 0, "redirectStart": 0,
                "redirectEnd": 0, "fetchStart": 0,
                "dnsStart": 0, "dnsEnd": 0,
                "connectStart": 0, "connectEnd": 0,
                "tlsStart": 0, "tlsEnd": 0,
                "requestStart": 0, "responseStart": 0,
                "responseEnd": 0,
            },
            "destination": "",
            "initiatorType": Value::Null,
            "initiator": {"type": "other"},
        });
        let base_params = |extra: Value| {
            let mut params = json!({
                "context": paused.context,
                "userContext": paused.user_context,
                "navigation": Value::Null,
                "redirectCount": 0,
                "request": request_json.clone(),
                "timestamp": now_unix_ms(),
                "isBlocked": false,
                "intercepts": [],
            });
            if let (Value::Object(map), Value::Object(extra)) =
                (&mut params, extra)
            {
                for (key, value) in extra {
                    map.insert(key, value);
                }
            }
            params
        };
        let response_json = |status: u16,
                             headers: &std::collections::HashMap<
            String,
            String,
        >,
                             body_size: usize| {
            json!({
                "url": paused.url,
                "protocol": "",
                "status": status,
                "statusText": status_text(status),
                "fromCache": false,
                "headers": headers.iter().map(|(name, value)| {
                    json!({"name": name,
                           "value": {"type": "string",
                                     "value": value}})
                }).collect::<Vec<_>>(),
                "mimeType": headers.iter()
                    .find(|(name, _)| name
                        .eq_ignore_ascii_case("content-type"))
                    .map(|(_, value)| value
                        .split(';').next().unwrap_or("")
                        .trim().to_string())
                    .unwrap_or_default(),
                "bytesReceived": body_size,
                "headersSize": headers.iter()
                    .map(|(n, v)| n.len() + v.len() + 4)
                    .sum::<usize>(),
                "bodySize": body_size,
                "content": {"size": body_size},
            })
        };
        match &resolution {
            InterceptResolution::Fulfill {
                status,
                headers,
                body,
                ..
            } => {
                let response =
                    response_json(*status, headers, body.len());
                if paused.phase == "beforeRequestSent" {
                    shared.record_bidi_event(
                        "network.responseStarted",
                        base_params(json!({"response": response.clone()})),
                    );
                }
                shared.record_bidi_event(
                    "network.responseCompleted",
                    base_params(json!({"response": response})),
                );
            }
            InterceptResolution::ContinueResponse {
                status,
                headers,
            } => {
                let status = status
                    .or(paused.response_status)
                    .unwrap_or(200);
                let headers = headers
                    .clone()
                    .unwrap_or_else(|| paused.response_headers.clone());
                shared.record_bidi_event(
                    "network.responseCompleted",
                    base_params(json!({
                        "response": response_json(status, &headers, 0),
                    })),
                );
            }
            InterceptResolution::Fail { .. } => {
                shared.record_bidi_event(
                    "network.fetchError",
                    base_params(json!({
                        "errorText": "net::ERR_ABORTED",
                    })),
                );
            }
            _ => {}
        }
    }
    let _ = paused.resolver.send(resolution);
    Ok(Value::Null)
}

struct PendingCommand(std::sync::Arc<SharedSession>);
impl Drop for PendingCommand {
    fn drop(&mut self) {
        self.0
            .pending_commands
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// File name for a download: explicit `download` attribute first,
/// then Content-Disposition, then the URL's last path segment.
/// Always reduced to a bare file name (no directories, no `..`).
fn download_filename(explicit: &str, disposition: Option<&str>, url: &str) -> String {
    let mut candidate = explicit.trim().to_string();
    if candidate.is_empty() {
        if let Some(disposition) = disposition {
            for part in disposition.split(';') {
                let part = part.trim();
                if let Some(value) = part
                    .strip_prefix("filename*=")
                    .or_else(|| part.strip_prefix("filename="))
                {
                    let value = value.trim().trim_matches('"');
                    // RFC 5987: charset'lang'percent-encoded
                    let decoded = match value.splitn(3, '\'').collect::<Vec<_>>().as_slice() {
                        [_, _, encoded] => percent_decode(encoded),
                        _ => value.to_string(),
                    };
                    candidate = decoded;
                    break;
                }
            }
        }
    }
    if candidate.is_empty() {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        if let Some(segment) = path.rsplit('/').next().filter(|s| !s.is_empty()) {
            if segment.contains('.') {
                candidate = percent_decode(segment);
            }
        }
    }
    let base = std::path::Path::new(&candidate)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "download".to_string()
    } else {
        cleaned
    }
}

/// Parse one interception rule from the driver payload. Shape:
/// `{id?, urlPattern|pattern|url, method?, resourceType?,
///   action: block|mock|fulfill|modifyHeaders|redirect|delay,
///   reason?, status?, headers?, body?, bodyBase64?, url?/redirectUrl?,
///   delayMs?}`. Unknown actions/fields that would change meaning
/// are invalid argument, never silently ignored.
fn parse_intercept_rule(body: &Value) -> Result<InterceptRule, WdError> {
    let pattern = body
        .get("urlPattern")
        .or_else(|| body.get("pattern"))
        .or_else(|| body.get("url"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            WdError::invalid_argument(
                "interception rule requires \"urlPattern\" (glob with * or substring)",
            )
        })?
        .to_string();
    if pattern.is_empty() {
        return Err(WdError::invalid_argument(
            "interception urlPattern must not be empty",
        ));
    }
    let action_name = body
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("block");
    let headers_object = |required: bool| -> Result<Vec<(String, Option<String>)>, WdError> {
        match body.get("headers") {
            Some(Value::Object(map)) => Ok(map
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        match v {
                            Value::Null => None,
                            Value::String(s) => Some(s.clone()),
                            other => Some(other.to_string()),
                        },
                    )
                })
                .collect()),
            Some(_) => Err(WdError::invalid_argument(
                "interception headers must be an object",
            )),
            None if required => Err(WdError::invalid_argument(
                "modifyHeaders rule requires \"headers\" object",
            )),
            None => Ok(Vec::new()),
        }
    };
    let action = match action_name {
        "block" | "fail" => InterceptAction::Block {
            reason: body
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("BlockedByClient")
                .to_string(),
        },
        "mock" | "fulfill" => {
            let status = body.get("status").and_then(|v| v.as_u64()).unwrap_or(200);
            if !(100..=599).contains(&status) {
                return Err(WdError::invalid_argument(format!(
                    "mock status {status} out of range (100-599)"
                )));
            }
            let body_bytes = if let Some(b64) =
                body.get("bodyBase64").and_then(|v| v.as_str())
            {
                base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| {
                        WdError::invalid_argument(format!("bodyBase64 is not base64: {e}"))
                    })?
            } else {
                body.get("body")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .as_bytes()
                    .to_vec()
            };
            InterceptAction::Mock {
                status: status as u16,
                headers: headers_object(false)?
                    .into_iter()
                    .filter_map(|(k, v)| v.map(|v| (k, v)))
                    .collect(),
                body: body_bytes,
            }
        }
        "modifyHeaders" | "headers" => InterceptAction::ModifyHeaders {
            headers: headers_object(true)?,
        },
        "modifyBody" | "modifyRequest" => {
            let body_bytes = if let Some(b64) =
                body.get("bodyBase64").and_then(|v| v.as_str())
            {
                base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| {
                        WdError::invalid_argument(format!(
                            "bodyBase64 is not base64: {e}"
                        ))
                    })?
            } else if let Some(text) = body.get("body").and_then(|v| v.as_str()) {
                text.as_bytes().to_vec()
            } else {
                return Err(WdError::invalid_argument(
                    "modifyBody rule requires \"body\" or \"bodyBase64\"",
                ));
            };
            InterceptAction::ModifyBody {
                body: body_bytes,
                headers: headers_object(false)?,
            }
        }
        "redirect" | "rewrite" => {
            let target = body
                .get("redirectUrl")
                .or_else(|| body.get("targetUrl"))
                .or_else(|| body.get("to"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    WdError::invalid_argument(
                        "redirect rule requires \"redirectUrl\"",
                    )
                })?;
            if !(target.starts_with("http://") || target.starts_with("https://")) {
                return Err(WdError::invalid_argument(format!(
                    "redirectUrl {target:?} must be an absolute http(s) URL"
                )));
            }
            InterceptAction::Redirect {
                url: target.to_string(),
            }
        }
        "delay" => InterceptAction::Delay {
            delay_ms: body.get("delayMs").and_then(|v| v.as_u64()).unwrap_or(0),
        },
        other => {
            return Err(WdError::invalid_argument(format!(
                "unknown interception action {other:?} (block, mock, \
                 modifyHeaders, modifyBody, redirect, delay)"
            )))
        }
    };
    Ok(InterceptRule {
        id: body
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        url_pattern: pattern,
        method: body
            .get("method")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_uppercase()),
        resource_type: body
            .get("resourceType")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        action,
    })
}

impl Session {
    /// Pump every window's event loop once while the client is
    /// idle. The future parks on the pages' real timer/network
    /// wakers (no fixed-frequency polling) and is cancel-safe,
    /// so the session loop selects it against incoming
    /// commands: a page timer fires at its due time even when
    /// no command is running — including one that opens a
    /// modal dialog, which then freezes this turn until the
    /// alert endpoints resolve it off-thread. Returns true
    /// when every page reached full idle.
    async fn pump_idle_turns(&mut self) -> bool {
        use std::future::Future;
        use std::task::Poll;
        let mut turns: Vec<_> = self
            .windows
            .iter_mut()
            .filter(|window| window.page.has_js())
            .map(|window| Box::pin(window.page.pump_idle_turn()))
            .collect();
        if turns.is_empty() {
            return true;
        }
        std::future::poll_fn(|cx| {
            let mut all_idle = true;
            let mut progressed = false;
            for turn in &mut turns {
                match turn.as_mut().poll(cx) {
                    Poll::Ready(idle) => {
                        all_idle &= idle;
                        progressed = true;
                    }
                    Poll::Pending => all_idle = false,
                }
            }
            if all_idle || progressed {
                Poll::Ready(all_idle)
            } else {
                Poll::Pending
            }
        })
        .await
    }
    fn page_mut(&mut self) -> &mut Page {
        let index = self.current.expect("window required ops checked in handle");
        &mut self.windows[index].page
    }

    /// Set Window Rect with strict partial validation: the
    /// parameters must be an object; x/y/width/height may be
    /// absent or null (unchanged), otherwise numbers (width and
    /// height non-negative); floats truncate in the response.
    /// Sizes clamp to a 100px minimum browser size, and the
    /// window returns to the normal state (leaving fullscreen
    /// and minimized) with the document geometry updated.
    async fn set_window_rect(&mut self, value: &Value) -> WdResult {
        let Some(map) = value.as_object() else {
            return Err(invalid("set window rect parameters must be an object"));
        };
        let mut parsed: Vec<(&str, f64)> = Vec::new();
        for field in ["x", "y", "width", "height"] {
            if let Some(item) = map.get(field) {
                if item.is_null() {
                    continue;
                }
                match json_number(item) {
                    Some(n) if !matches!(field, "width" | "height") || n >= 0.0 => {
                        parsed.push((field, n));
                    }
                    _ => {
                        return Err(invalid(format!(
                            "window rect {field} must be a {}number",
                            if matches!(field, "width" | "height") {
                                "non-negative "
                            } else {
                                ""
                            }
                        )))
                    }
                }
            }
        }
        let index = self.current.expect("checked");
        let handle = self.windows[index].handle.clone();
        let was_fullscreen =
            self.windows[index].state == WindowState::Fullscreen;
        let (mut width, mut height) =
            if self.windows[index].state == WindowState::Minimized {
                self.windows[index].restore_rect
            } else {
                self.windows[index].page.viewport()
            };
        let (mut x, mut y) = self
            .window_positions
            .get(&handle)
            .copied()
            .unwrap_or((0, 0));
        for (field, n) in parsed {
            match field {
                "x" => x = n as i64,
                "y" => y = n as i64,
                "width" => width = n as f32,
                _ => height = n as f32,
            }
        }
        width = width.max(100.0);
        height = height.max(100.0);
        self.window_positions.insert(handle, (x, y));
        self.windows[index].state = WindowState::Normal;
        self.windows[index].restore_rect = (width, height);
        self.windows[index].page.set_viewport(width, height);
        if was_fullscreen {
            let _ = self.windows[index]
                .page
                .execute_sync(
                    "if (document.fullscreenElement && \
                        document.exitFullscreen) { \
                       try { document.exitFullscreen(); } catch (e) {} \
                     } return null;",
                    &json!([]),
                )
                .await;
        }
        self.apply_geometry(index).await;
        Ok(self.window_rect())
    }

    /// Record element/shadow references in a command result as
    /// issued in the given browsing context (BiDi evaluate
    /// target) or the classic current window+frame, so the
    /// same reference is known to classic commands in that
    /// context (interop shared ids).
    fn record_known_refs(
        &mut self,
        value: &Value,
        bidi_context: Option<&str>,
    ) {
        let (handle, frame) = match bidi_context {
            Some(context) => {
                let Some((index, child)) =
                    self.resolve_bidi_context(context)
                else {
                    return;
                };
                let handle = self.windows[index].handle.clone();
                let frame = child.and_then(|context_id| {
                    self.windows[index]
                        .page
                        .child_contexts()
                        .into_iter()
                        .find(|entry| entry.context_id == context_id)
                        .and_then(|entry| entry.frame_id)
                });
                (handle, frame)
            }
            None => {
                let Some(index) = self.current else {
                    return;
                };
                if index >= self.windows.len() {
                    return;
                }
                (
                    self.windows[index].handle.clone(),
                    self.windows[index].page.current_frame(),
                )
            }
        };
        fn walk(value: &Value, found: &mut Vec<(bool, String)>) {
            match value {
                Value::Object(map) => {
                    if map.len() == 1 {
                        if let Some(id) =
                            map.get(ELEMENT_KEY).and_then(|v| v.as_str())
                        {
                            // BiDi serializer carries a shadow
                            // root node under the element key
                            // with a shadow- id.
                            found.push((
                                !id.starts_with("shadow-"),
                                id.to_string(),
                            ));
                            return;
                        }
                        if let Some(id) =
                            map.get(SHADOW_KEY).and_then(|v| v.as_str())
                        {
                            found.push((false, id.to_string()));
                            return;
                        }
                    }
                    // BiDi node values carry the same id as
                    // sharedId; shadow roots are shadow-*.
                    if let Some(id) =
                        map.get("sharedId").and_then(|v| v.as_str())
                    {
                        found.push((
                            !id.starts_with("shadow-"),
                            id.to_string(),
                        ));
                    }
                    for item in map.values() {
                        walk(item, found);
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        walk(item, found);
                    }
                }
                _ => {}
            }
        }
        let mut found = Vec::new();
        walk(value, &mut found);
        for (is_element, id) in found {
            if is_element {
                self.known_elements.insert((handle.clone(), id), frame);
            } else {
                self.known_shadows.insert((handle.clone(), id), frame);
            }
        }
    }

    /// Resolve window markers in a BiDi evaluate result:
    /// proxy markers become the target window handle for the
    /// BiDi serializer; context markers stay numeric (the
    /// serializer knows the owning top-level context).
    fn translate_bidi_result_refs(&self, value: &mut Value) {
        match value {
            Value::Object(map) => {
                if let Some(id) = map
                    .get("__rapidon_window_proxy")
                    .and_then(|v| v.as_str())
                    .map(|id| id.to_string())
                {
                    if let Some(handle) = self.resolve_proxy(&id) {
                        if map.len() == 1 {
                            *value = json!({
                                "__rapidon_window_handle": handle
                            });
                            return;
                        }
                        // Serializer windowproxy object: swap
                        // the proxy marker for the handle the
                        // BiDi serializer finishes from.
                        map.remove("__rapidon_window_proxy");
                        map.insert(
                            "__windowHandle".to_string(),
                            Value::String(handle),
                        );
                    }
                }
                for item in map.values_mut() {
                    self.translate_bidi_result_refs(item);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.translate_bidi_result_refs(item);
                }
            }
            _ => {}
        }
    }

    /// Record classic result references and translate window
    /// markers. Element/shadow ids are the engine ids
    /// themselves — unique per page by construction and shared
    /// with BiDi `sharedId` (interop) — so identity is kept
    /// and only ownership (window+frame) is recorded for the
    /// known-element checks. Window markers become W3C
    /// window/frame references: top-level is the window
    /// handle, a child frame is its BiDi context id.
    fn translate_result_refs(&mut self, value: &mut Value) {
        let Some(index) = self.current else {
            return;
        };
        if index >= self.windows.len() {
            return;
        }
        let handle = self.windows[index].handle.clone();
        let frame = self.windows[index].page.current_frame();
        fn walk(
            session: &mut Session,
            handle: &str,
            frame: Option<u32>,
            value: &mut Value,
        ) {
            match value {
                Value::Object(map) => {
                    if map.len() == 1 {
                        for (key, is_element) in
                            [(ELEMENT_KEY, true), (SHADOW_KEY, false)]
                        {
                            if let Some(id) =
                                map.get(key).and_then(|v| v.as_str())
                            {
                                let id = id.to_string();
                                session.classic_refs.insert(
                                    id.clone(),
                                    (
                                        is_element,
                                        handle.to_string(),
                                        frame,
                                        id.clone(),
                                    ),
                                );
                                if is_element {
                                    session.known_elements.insert(
                                        (handle.to_string(), id),
                                        frame,
                                    );
                                } else {
                                    session.known_shadows.insert(
                                        (handle.to_string(), id),
                                        frame,
                                    );
                                }
                                return;
                            }
                        }
                        if let Some(context_id) = map
                            .get("__rapidon_window_context")
                            .and_then(|v| v.as_u64())
                        {
                            *value = if context_id == 0 {
                                json!({WINDOW_KEY: handle})
                            } else {
                                json!({FRAME_KEY: child_context_id(
                                    handle,
                                    context_id as u32,
                                )})
                            };
                            return;
                        }
                        if let Some(id) = map
                            .get("__rapidon_window_proxy")
                            .and_then(|v| v.as_str())
                        {
                            if let Some(target) =
                                session.resolve_proxy(id)
                            {
                                *value = json!({WINDOW_KEY: target});
                                return;
                            }
                            // Window opened by this very script:
                            // its handle is registered when the
                            // queues drain; handle() re-runs this
                            // translation then.
                            return;
                        }
                    }
                    for item in map.values_mut() {
                        walk(session, handle, frame, item);
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        walk(session, handle, frame, item);
                    }
                }
                _ => {}
            }
        }
        walk(self, &handle, frame, value);
    }

    /// Engine id behind a classic id (identity for references
    /// issued outside the classic surface, e.g. BiDi/CDP).
    fn resolve_engine_id(&self, id: &str) -> String {
        match self.classic_refs.get(id) {
            Some((_, _, _, engine_id)) => engine_id.clone(),
            None => id.to_string(),
        }
    }

    /// Rewrite classic ids in a command to engine ids, after
    /// precheck_classic has validated them (A3).
    fn translate_input_refs(&self, op: &mut Op) {
        // Window/frame references resolve against the owning
        // top-level window of the executing context.
        let owner = match op {
            Op::BiDiEvaluate { context, .. } => {
                parse_child_context_id(context)
                    .map(|(handle, _)| handle.to_string())
                    .unwrap_or_else(|| context.clone())
            }
            _ => self
                .current
                .and_then(|index| self.windows.get(index))
                .map(|window| window.handle.clone())
                .unwrap_or_default(),
        };
        fn walk(session: &Session, owner: &str, value: &mut Value) {
            match value {
                Value::Object(map) => {
                    if map.len() == 1 {
                        for key in [WINDOW_KEY, FRAME_KEY] {
                            if let Some(id) =
                                map.get(key).and_then(|v| v.as_str())
                            {
                                let id = id.to_string();
                                if id == owner {
                                    *value = json!({
                                        "__rapidon_window_context": 0
                                    });
                                    return;
                                }
                                if let Some((handle, context_id)) =
                                    parse_child_context_id(&id)
                                {
                                    if handle == owner {
                                        *value = json!({
                                            "__rapidon_window_context":
                                                context_id
                                        });
                                        return;
                                    }
                                }
                                if session.window_index(&id).is_some() {
                                    *value = json!({
                                        "__rapidon_window_proxy":
                                            format!("handle:{id}")
                                    });
                                    return;
                                }
                                // Unknown/removed window or a
                                // frame of another window: leave
                                // the reference for the engine to
                                // reject as an unknown object
                                // rather than aliasing a live one.
                                return;
                            }
                        }
                    }
                    for key in [ELEMENT_KEY, SHADOW_KEY] {
                        if let Some(id) =
                            map.get(key).and_then(|v| v.as_str())
                        {
                            let resolved =
                                session.resolve_engine_id(id);
                            map.insert(
                                key.to_string(),
                                Value::String(resolved),
                            );
                        }
                    }
                    for item in map.values_mut() {
                        walk(session, owner, item);
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        walk(session, owner, item);
                    }
                }
                _ => {}
            }
        }
        match op {
            Op::ElementClick(id)
            | Op::ElementClear(id)
            | Op::ElementSubmit(id)
            | Op::ElementText(id)
            | Op::ElementDisplayed(id)
            | Op::ElementEnabled(id)
            | Op::ElementSelected(id)
            | Op::ElementName(id)
            | Op::ElementRect(id)
            | Op::ElementScreenshot(id)
            | Op::ShadowRoot(id)
            | Op::ComputedLabel(id)
            | Op::ComputedRole(id) => {
                *id = self.resolve_engine_id(id);
            }
            Op::ElementValue { id, .. }
            | Op::ElementAttribute { id, .. }
            | Op::ElementProperty { id, .. }
            | Op::ElementCss { id, .. } => {
                *id = self.resolve_engine_id(id);
            }
            Op::Find { scope, .. } => match scope {
                FindScope::Element(id) | FindScope::Shadow(id) => {
                    *id = self.resolve_engine_id(id);
                }
                FindScope::Document => {}
            },
            Op::ExecuteSync { args, .. }
            | Op::ExecuteAsync { args, .. } => walk(self, &owner, args),
            Op::BiDiEvaluate { args, .. } => walk(self, &owner, args),
            Op::Actions(payload) => walk(self, &owner, payload),
            Op::SwitchFrame(value) => walk(self, &owner, value),
            _ => {}
        }
    }

    /// W3C "get a known element": an id this session did not
    /// issue in the current window+frame (unknown id, a shadow
    /// root id, an element from another window or frame) is
    /// no such element, not stale. A known id passes through
    /// to the engine, which reports stale if it detached.
    /// Classic ids are session-unique (translate_result_refs),
    /// so a classic id issued elsewhere is decided by its own
    /// record and never aliases an engine id in this window.
    fn check_known_element(&self, id: &str) -> Result<(), WdError> {
        let Some(index) = self.current else {
            return Ok(());
        };
        let window = &self.windows[index];
        if let Some((is_element, owner, frame, _)) =
            self.classic_refs.get(id)
        {
            if *is_element
                && *owner == window.handle
                && *frame == window.page.current_frame()
            {
                return Ok(());
            }
            return Err(WdError::new(
                404,
                "no such element",
                format!("no such element: {id}"),
            ));
        }
        match self
            .known_elements
            .get(&(window.handle.clone(), id.to_string()))
        {
            Some(owner) if *owner == window.page.current_frame() => Ok(()),
            _ => Err(WdError::new(
                404,
                "no such element",
                format!("no such element: {id}"),
            )),
        }
    }

    /// W3C "get a known shadow root", same rule as elements.
    fn check_known_shadow(&self, id: &str) -> Result<(), WdError> {
        let Some(index) = self.current else {
            return Ok(());
        };
        let window = &self.windows[index];
        if let Some((is_element, owner, frame, _)) =
            self.classic_refs.get(id)
        {
            if !*is_element
                && *owner == window.handle
                && *frame == window.page.current_frame()
            {
                return Ok(());
            }
            return Err(WdError::new(
                404,
                "no such shadow root",
                format!("no such shadow root: {id}"),
            ));
        }
        match self
            .known_shadows
            .get(&(window.handle.clone(), id.to_string()))
        {
            Some(owner) if *owner == window.page.current_frame() => Ok(()),
            _ => Err(WdError::new(
                404,
                "no such shadow root",
                format!("no such shadow root: {id}"),
            )),
        }
    }

    /// Classic commands that address the current browsing
    /// context: with the current frame removed (frame_closed)
    /// they fail `no such window` (A3). Top-level commands
    /// (navigate/back/forward/refresh, title, screenshot,
    /// print, window rect/state, new/close/switch window,
    /// alert handling) are deliberately not blocked: WPT
    /// closed_frame tests expect them to keep working.
    fn check_frame_open(&self, op: &Op) -> Result<(), WdError> {
        let Some(index) = self.current else {
            return Ok(());
        };
        if !self.windows[index].frame_closed {
            return Ok(());
        }
        let blocked = match op {
            Op::GetUrl
            | Op::Source
            | Op::Find { .. }
            | Op::ActiveElement
            | Op::ElementClick(_)
            | Op::ElementClear(_)
            | Op::ElementSubmit(_)
            | Op::ElementText(_)
            | Op::ElementDisplayed(_)
            | Op::ElementEnabled(_)
            | Op::ElementSelected(_)
            | Op::ElementName(_)
            | Op::ElementRect(_)
            | Op::ElementScreenshot(_)
            | Op::ShadowRoot(_)
            | Op::ComputedLabel(_)
            | Op::ComputedRole(_)
            | Op::ElementValue { .. }
            | Op::ElementAttribute { .. }
            | Op::ElementProperty { .. }
            | Op::ElementCss { .. }
            | Op::ExecuteSync { .. }
            | Op::ExecuteAsync { .. }
            | Op::Actions(_)
            | Op::ReleaseActions
            | Op::GetCookies
            | Op::GetCookie(_)
            | Op::AddCookie(_)
            | Op::DeleteCookie(_)
            | Op::DeleteAllCookies => true,
            Op::SwitchFrame(value) => {
                !matches!(parse_frame_target(value), Ok(FrameTarget::Top))
            }
            _ => false,
        };
        if blocked {
            Err(WdError::new(
                404,
                "no such window",
                "the current frame was removed from the document; \
                 switch to the top-level frame or navigate first",
            ))
        } else {
            Ok(())
        }
    }

    /// First dead step in the selected frame path, if the
    /// selected frame (or an ancestor) was removed from the
    /// document. A step is dead when its browsing context is
    /// no longer attached; context ids are stable across
    /// frame navigations, so a navigated frame stays alive.
    fn frame_dead_depth(&mut self, index: usize) -> Option<usize> {
        let path = self.windows[index].frame_path.clone();
        if path.is_empty() {
            return None;
        }
        let live: std::collections::HashSet<u32> = self.windows[index]
            .page
            .child_contexts()
            .iter()
            .map(|child| child.context_id)
            .collect();
        path.iter().position(|(_, context_id)| match context_id {
            Some(context_id) => !live.contains(context_id),
            None => false,
        })
    }

    /// Classic argument validation + reference resolution,
    /// before the engine runs the command (A1/A3/A4). Only
    /// classic ops are checked; BiDi/CDP keep their own paths.
    fn precheck_classic(&self, op: &Op) -> Result<(), WdError> {
        match op {
            Op::ElementClick(id)
            | Op::ElementClear(id)
            | Op::ElementSubmit(id)
            | Op::ElementText(id)
            | Op::ElementDisplayed(id)
            | Op::ElementEnabled(id)
            | Op::ElementSelected(id)
            | Op::ElementName(id)
            | Op::ElementRect(id)
            | Op::ElementScreenshot(id)
            | Op::ShadowRoot(id)
            | Op::ComputedLabel(id)
            | Op::ComputedRole(id) => self.check_known_element(id),
            Op::ElementValue { id, .. }
            | Op::ElementAttribute { id, .. }
            | Op::ElementProperty { id, .. }
            | Op::ElementCss { id, .. } => self.check_known_element(id),
            Op::Find { using, scope, .. } => {
                // Argument validation precedes reference
                // resolution: an unknown locator strategy is
                // invalid argument even when the scope element
                // id is also unknown.
                if !matches!(
                    using.as_str(),
                    "css selector"
                        | "xpath"
                        | "id"
                        | "name"
                        | "class name"
                        | "tag name"
                        | "link text"
                        | "partial link text"
                ) {
                    return Err(invalid(format!(
                        "unknown locator strategy: {using}"
                    )));
                }
                match scope {
                    FindScope::Element(id) => self.check_known_element(id),
                    FindScope::Shadow(id) => self.check_known_shadow(id),
                    FindScope::Document => Ok(()),
                }
            }
            Op::ExecuteSync { args, .. } | Op::ExecuteAsync { args, .. } => {
                let (elements, shadows) = validate_script_args(args)?;
                for id in &elements {
                    self.check_known_element(id)?;
                }
                for id in &shadows {
                    self.check_known_shadow(id)?;
                }
                // Window/frame reference arguments must name a
                // real window / a frame of the current window;
                // anything else is no such window/frame, not a
                // plain object argument.
                fn walk(
                    session: &Session,
                    owner: &str,
                    value: &Value,
                ) -> Result<(), WdError> {
                    match value {
                        Value::Object(map) => {
                            if let Some(id) = map
                                .get(WINDOW_KEY)
                                .and_then(|v| v.as_str())
                            {
                                if session.window_index(id).is_none() {
                                    return Err(WdError::new(
                                        404,
                                        "no such window",
                                        format!("no such window: {id}"),
                                    ));
                                }
                            }
                            if let Some(id) = map
                                .get(FRAME_KEY)
                                .and_then(|v| v.as_str())
                            {
                                let valid = parse_child_context_id(id)
                                    .map(|(handle, _)| handle == owner)
                                    .unwrap_or(false);
                                if !valid {
                                    return Err(WdError::new(
                                        404,
                                        "no such frame",
                                        format!("no such frame: {id}"),
                                    ));
                                }
                            }
                            for item in map.values() {
                                walk(session, owner, item)?;
                            }
                            Ok(())
                        }
                        Value::Array(items) => {
                            for item in items {
                                walk(session, owner, item)?;
                            }
                            Ok(())
                        }
                        _ => Ok(()),
                    }
                }
                let owner = self
                    .current
                    .and_then(|index| self.windows.get(index))
                    .map(|window| window.handle.clone())
                    .unwrap_or_default();
                walk(self, &owner, args)
            }
            Op::Actions(payload) => {
                for id in validate_actions(payload)? {
                    self.check_known_element(&id)?;
                }
                Ok(())
            }
            Op::SwitchFrame(value) => match parse_frame_target(value)? {
                FrameTarget::Element(id) => self.check_known_element(&id),
                _ => Ok(()),
            },
            Op::Print(value) => parse_print_options(value).map(|_| ()),
            Op::AddCredential { body, .. } => validate_credential_body(body),
            _ => Ok(()),
        }
    }

    fn window_rect(&mut self) -> Value {
        let index = self.current.expect("checked");
        let (width, height) = self.windows[index].page.viewport();
        let (x, y) = self
            .window_positions
            .get(&self.windows[index].handle)
            .copied()
            .unwrap_or((0, 0));
        // Exactly the W3C rect shape; the document observes
        // the same numbers as screenX/screenY/outerWidth/
        // outerHeight via the geometry getters.
        json!({"x": x, "y": y, "width": width as i64,
               "height": height as i64})
    }

    /// Headless window-state transitions (L8). Maximize fills
    /// the emulated screen's available area, fullscreen the
    /// whole screen (and flips document.fullscreenElement +
    /// window.fullScreen), minimize hides the document
    /// (document.hidden) with a 1px-high rect until restored
    /// by maximize/fullscreen/set-rect. The screen size is
    /// read from the page so emulation overrides stay
    /// coherent. No OS window is faked.
    async fn set_window_state(&mut self, state: WindowState) -> WdResult {
        let index = self.current.expect("checked");
        // [availWidth, availHeight, width, height] of the
        // emulated screen as the document sees it.
        let screen = self.windows[index]
            .page
            .execute_sync(
                "return [screen.availWidth, screen.availHeight, \
                         screen.width, screen.height];",
                &json!([]),
            )
            .await
            .ok()
            .and_then(|v| {
                let items = v.as_array()?;
                let num = |i: usize| {
                    items.get(i).and_then(|n| n.as_f64()).map(|n| n as f32)
                };
                Some((num(0)?, num(1)?, num(2)?, num(3)?))
            })
            .unwrap_or((self.screen.0, self.screen.1, self.screen.0, self.screen.1));
        let window = &mut self.windows[index];
        if window.state == WindowState::Normal {
            window.restore_rect = window.page.viewport();
        }
        window.state = state;
        match state {
            WindowState::Maximized => {
                window.page.set_viewport(screen.0, screen.1);
            }
            WindowState::Fullscreen => {
                window.page.set_viewport(screen.2, screen.3);
            }
            WindowState::Minimized => {
                let (w, _) = window.restore_rect;
                window.page.set_viewport(w, 1.0);
            }
            WindowState::Normal => {
                let (w, h) = window.restore_rect;
                window.page.set_viewport(w, h);
            }
        }
        self.apply_geometry(index).await;
        let fullscreen = state == WindowState::Fullscreen;
        let _ = self.windows[index]
            .page
            .execute_sync(
                "if (arguments[0]) {\
                   if (!document.fullscreenElement) {\
                     var el = document.documentElement;\
                     if (el.requestFullscreen) {\
                       try { el.requestFullscreen(); } catch (e) {}\
                     }\
                   }\
                 } else if (document.fullscreenElement &&\
                            document.exitFullscreen) {\
                   try { document.exitFullscreen(); } catch (e) {}\
                 }\
                 return document.fullscreenElement ?\
                   document.fullscreenElement.tagName : null;",
                &json!([fullscreen]),
            )
            .await;
        Ok(self.window_rect())
    }

    fn new_window_handle(&mut self) -> String {
        self.next_window += 1;
        format!("window-{}-{}", self.session_id, self.next_window)
    }

    async fn open_window(&mut self, url: &str) -> Result<String, WdError> {
        // A WebDriver-created window starts on about:blank and
        // its first navigation replaces that entry, so script
        // may close it like a script-opened window.
        self.open_named_window(url, "", true, None).await
    }

    async fn open_named_window(
        &mut self,
        url: &str,
        name: &str,
        script_opened: bool,
        opener: Option<&str>,
    ) -> Result<String, WdError> {
        if self.windows.len() >= MAX_WINDOWS {
            return Err(WdError::unsupported(format!(
                "maximum {MAX_WINDOWS} windows per session"
            )));
        }
        let mut page = self.browser.new_page();
        let timeout = self.timeouts.page_load_ms.map(Duration::from_millis);
        // window.open("javascript:...") creates a context with
        // a planned navigation; the script itself is not a
        // document load.
        let goto_url = if url.starts_with("javascript:") {
            "about:blank"
        } else {
            url
        };
        page.goto(goto_url, timeout, self.wait_strategy)
            .await
            .map_err(WdError::from)?;
        let handle = self.new_window_handle();
        if let Some(opener_handle) = opener {
            let opener_url = self
                .windows
                .iter_mut()
                .find(|w| w.handle == opener_handle)
                .map(|w| w.page.url())
                .unwrap_or_else(|| "about:blank".to_string());
            let opener_name = self
                .windows
                .iter()
                .find(|w| w.handle == opener_handle)
                .map(|w| w.name.clone())
                .unwrap_or_default();
            page.set_opener(opener_handle, &opener_url, &opener_name);
        }
        let restore_rect = page.viewport();
        self.windows.push(Window {
            handle: handle.clone(),
            page,
            name: name.to_string(),
            script_opened,
            opener: opener.map(|handle| handle.to_string()),
            planned_navigation: !url.is_empty()
                && url != "about:blank",
            state: WindowState::Normal,
            restore_rect,
            user_context: "default".to_string(),
            extra_headers: HashMap::new(),
            frame_closed: false,
            frame_closed_depth: None,
            frame_path: Vec::new(),
            geometry_dirty: true,
        });
        // Global/user-context emulation overrides apply to new
        // windows too (round 100% C1).
        let index = self.windows.len() - 1;
        self.apply_overrides_to(index).await;
        Ok(handle)
    }

    fn window_index(&self, handle: &str) -> Option<usize> {
        self.windows.iter().position(|w| w.handle == handle)
    }

    /// Resolve a BiDi browsing-context id: a top-level handle
    /// gives `(window, None)`; a child id
    /// (`{handle}/frame-{context}`) gives `(window, Some(id))`
    /// only while that frame is still attached — a removed
    /// frame resolves to `None` (`no such frame` upstream).
    fn resolve_bidi_context(
        &mut self,
        context: &str,
    ) -> Option<(usize, Option<u32>)> {
        if let Some(index) = self.window_index(context) {
            return Some((index, None));
        }
        let (handle, context_id) = parse_child_context_id(context)?;
        let index = self.window_index(handle)?;
        let attached = self.windows[index]
            .page
            .child_contexts()
            .iter()
            .any(|child| child.context_id == context_id);
        attached.then_some((index, Some(context_id)))
    }

    /// Current BiDi snapshot of every browsing context
    /// (top-level windows and their child frames).
    fn build_bidi_snapshot(&mut self) -> Vec<BidiContextSnapshot> {
        let mut snapshot = Vec::new();
        for window in &mut self.windows {
            let top_url = window.page.url();
            snapshot.push(BidiContextSnapshot {
                context: window.handle.clone(),
                origin: origin_of(&top_url),
                url: top_url.clone(),
                parent: None,
                user_context: window.user_context.clone(),
                client_window: window.handle.clone(),
                planned_navigation: window.planned_navigation,
                planned_url: String::new(),
                original_opener: window.opener.clone(),
                // Document identity: changes exactly when a
                // new document commits (not pushState).
                realm_key: format!(
                    "doc:{}",
                    window.page.document_history_start()
                ),
            });
            let children = window.page.child_contexts();
            // Origin per context id, resolving opaque documents
            // through their creator chain.
            let mut origins: std::collections::HashMap<u32, String> =
                std::collections::HashMap::new();
            origins.insert(0, origin_of(&top_url));
            for _ in 0..=children.len() {
                for child in &children {
                    if origins.contains_key(&child.context_id) {
                        continue;
                    }
                    let own = origin_of(&child.url);
                    if child.url.contains("://") {
                        origins.insert(child.context_id, own);
                    } else if let Some(parent) =
                        origins.get(&child.parent_context_id)
                    {
                        origins.insert(child.context_id, parent.clone());
                    }
                }
            }
            for child in children {
                let parent = if child.parent_context_id == 0 {
                    window.handle.clone()
                } else {
                    child_context_id(&window.handle, child.parent_context_id)
                };
                snapshot.push(BidiContextSnapshot {
                    context: child_context_id(&window.handle, child.context_id),
                    url: child.url,
                    parent: Some(parent),
                    user_context: window.user_context.clone(),
                    client_window: window.handle.clone(),
                    planned_navigation: child.planned_navigation,
                    planned_url: child.planned_url,
                    original_opener: None,
                    realm_key: child
                        .frame_id
                        .map(|frame| frame.to_string())
                        .unwrap_or_default(),
                    origin: origins
                        .get(&child.context_id)
                        .cloned()
                        .unwrap_or_default(),
                });
            }
        }
        snapshot
    }

    /// Mark one context's snapshot entry current after its
    /// navigation events were recorded directly, so the poll
    /// diff does not re-emit them. Children are left stale on
    /// purpose: their creation/destruction diffs still fire.
    fn sync_bidi_snapshot_entry(&mut self, context: &str) {
        let current = self.build_bidi_snapshot();
        if let Some(fresh) =
            current.iter().find(|entry| entry.context == context)
        {
            match self
                .bidi_context_snapshot
                .iter_mut()
                .find(|entry| entry.context == context)
            {
                Some(entry) => *entry = fresh.clone(),
                None => self.bidi_context_snapshot.push(fresh.clone()),
            }
        }
    }

    /// Resolve a WindowProxy id to a real handle: `handle:<handle>`
    /// ids (opener proxies) resolve directly, opener-page proxy ids
    /// through the map built when the window was created.
    fn resolve_proxy(&self, id: &str) -> Option<String> {
        if let Some(handle) = id.strip_prefix("handle:") {
            return Some(handle.to_string());
        }
        self.proxy_handles.get(id).cloned()
    }

    fn apply_emulation_all(&mut self) {
        for window in &mut self.windows {
            window.page.apply_emulation();
        }
    }

    /// Effective layered override value for one window (round
    /// 100%, C1).
    fn effective_override(&self, kind: &str, index: usize) -> Option<Value> {
        let window = self.windows.get(index)?;
        self.emulation_overrides
            .get(kind)?
            .effective(&window.handle, &window.user_context)
    }

    /// Push every layered override's effective value into one
    /// window: screen area, wire UA, client-hints headers
    /// (merged over network.setExtraHeaders), and the in-page
    /// values the preload getters read.
    async fn apply_overrides_to(&mut self, index: usize) {
        if index >= self.windows.len() {
            return;
        }
        let screen = self.effective_override("screen", index);
        let user_agent = self.effective_override("userAgent", index);
        let client_hints = self.effective_override("clientHints", index);
        let geo_error = self.effective_override("geolocationError", index);
        let default_screen = self.browser.config().screen;
        let default_ua = self.browser.user_agent();
        let window = &mut self.windows[index];
        window.page.set_screen_override(match &screen {
            Some(value) => Some((
                value.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0)
                    as f32,
                value.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0)
                    as f32,
            )),
            None => default_screen,
        });
        let ua = user_agent
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap_or(&default_ua)
            .to_string();
        window.page.set_user_agent_wire(&ua).await;
        let mut headers = window.extra_headers.clone();
        if let Some(hints) = &client_hints {
            for (name, value) in client_hints_headers(hints) {
                headers.insert(name, value);
            }
        }
        if self.gpc {
            headers.insert("Sec-GPC".to_string(), "1".to_string());
        }
        window.page.set_extra_http_headers(headers).await;
        if window.page.has_js() {
            // Always the effective UA (override or default):
            // the preload getter's captured native UA can be
            // polluted by a wire-UA document, so null must not
            // mean "fall back to whatever was captured".
            let script = bidi::emulation_override_script(
                Some(&ua),
                client_hints.as_ref(),
                geo_error.as_ref(),
            );
            let _ = window.page.execute_sync(&script, &json!([])).await;
        }
    }

    fn sync_interception_engine(&mut self) {
        let needed = self.browser.intercept().lock().unwrap().needs_engine();
        for window in &mut self.windows {
            window.page.set_interception_engine_enabled(needed);
        }
    }

    /// Push real window state into every page's WindowProxy stubs
    /// (closed/url/name), so `proxy.closed` and `proxy.location.href`
    /// track the real window after each command.
    fn sync_all_proxies(&mut self) {
        // Fast path: with no known proxies and a single window, no
        // WindowProxy can exist anywhere (window.open would have
        // registered a proxy id and a second window).
        if self.proxy_handles.is_empty() && self.windows.len() <= 1 {
            return;
        }
        let mut states: Vec<(String, bool, String, String)> = Vec::new();
        for window in &mut self.windows {
            states.push((
                window.handle.clone(),
                false,
                window.page.url(),
                window.name.clone(),
            ));
        }
        let live: std::collections::HashSet<&str> =
            states.iter().map(|(h, _, _, _)| h.as_str()).collect();
        let mut list: Vec<Value> = Vec::new();
        for (proxy_id, handle) in &self.proxy_handles {
            match states.iter().find(|(h, _, _, _)| h == handle) {
                Some((_, _, url, name)) => list.push(json!({
                    "id": proxy_id, "closed": false, "url": url, "name": name,
                })),
                None => list.push(json!({
                    "id": proxy_id, "closed": true,
                })),
            }
        }
        for (handle, _, url, name) in &states {
            list.push(json!({
                "id": format!("handle:{handle}"),
                "closed": false, "url": url, "name": name,
            }));
        }
        for (proxy_id, handle) in &self.proxy_handles {
            if !live.contains(handle.as_str()) {
                let _ = proxy_id;
            }
        }
        let list = Value::Array(list);
        for window in &mut self.windows {
            window.page.sync_proxies(&list);
        }
    }

    async fn process_download(
        &mut self,
        source_handle: &str,
        request: &Value,
    ) {
        let url = request
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let explicit = request
            .get("filename")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if self.downloads_denied {
            let filename = download_filename(&explicit, None, &url);
            self.downloads.push(DownloadRecord {
                context: source_handle.to_string(),
                filename,
                path: String::new(),
                url,
                size: 0,
                state: "failed".to_string(),
                error: Some(
                    "download denied by browser.setDownloadBehavior".to_string(),
                ),
                at_unix_ms: now_unix_ms(),
            });
            return;
        }
        let index = match self.window_index(source_handle) {
            Some(index) => index,
            None => return,
        };
        let result = self.windows[index].page.download_bytes(&url).await;
        match result {
            Ok((bytes, disposition)) => {
                let filename =
                    download_filename(&explicit, disposition.as_deref(), &url);
                let mut record =
                    self.store_download(filename, url, bytes);
                record.context = source_handle.to_string();
                self.downloads.push(record);
            }
            Err(e) => {
                let filename = download_filename(&explicit, None, &url);
                self.downloads.push(DownloadRecord {
                    context: source_handle.to_string(),
                    filename,
                    path: String::new(),
                    url,
                    size: 0,
                    state: "failed".to_string(),
                    error: Some(e.to_string()),
                    at_unix_ms: now_unix_ms(),
                });
            }
        }
    }

    fn store_download(
        &self,
        filename: String,
        url: String,
        bytes: Vec<u8>,
    ) -> DownloadRecord {
        let mut path = self.download_dir.join(&filename);
        if path.exists() {
            let stem = std::path::Path::new(&filename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("download")
                .to_string();
            let ext = std::path::Path::new(&filename)
                .extension()
                .and_then(|s| s.to_str())
                .map(|e| format!(".{e}"))
                .unwrap_or_default();
            for n in 1..1000 {
                path = self.download_dir.join(format!("{stem} ({n}){ext}"));
                if !path.exists() {
                    break;
                }
            }
        }
        let final_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&filename)
            .to_string();
        // I5: create-new only; a pre-planted symlink/file at the
        // target is never followed or truncated.
        let write_result = std::fs::create_dir_all(&self.download_dir).and_then(|_| {
            match write_file_create_new(&path, &bytes) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stem = std::path::Path::new(&filename)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("download")
                        .to_string();
                    let ext = std::path::Path::new(&filename)
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|e| format!(".{e}"))
                        .unwrap_or_default();
                    for n in 1..1000 {
                        let candidate =
                            self.download_dir.join(format!("{stem} ({n}){ext}"));
                        match write_file_create_new(&candidate, &bytes) {
                            Ok(()) => return Ok(()),
                            Err(e)
                                if e.kind()
                                    == std::io::ErrorKind::AlreadyExists =>
                            {
                                continue
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "no free download file name",
                    ))
                }
                Err(e) => Err(e),
            }
        });
        match write_result {
            Ok(()) => DownloadRecord {
                context: String::new(),
                filename: final_name,
                path: path.to_string_lossy().into_owned(),
                url,
                size: bytes.len() as u64,
                state: "complete".to_string(),
                error: None,
                at_unix_ms: now_unix_ms(),
            },
            Err(e) => DownloadRecord {
                context: String::new(),
                filename: final_name,
                path: String::new(),
                url,
                size: 0,
                state: "failed".to_string(),
                error: Some(format!("cannot write download: {e}")),
                at_unix_ms: now_unix_ms(),
            },
        }
    }

    /// Save `Content-Disposition: attachment` document responses
    /// seen in capture (navigation-triggered downloads). Anchor
    /// downloads are handled separately and fetch as `Fetch`
    /// resource type, so they are not double-saved here. Captured
    /// bodies are capped by the capture store; a truncated body is
    /// recorded as such, never as complete.
    fn scan_disposition_downloads(&mut self) {
        if !self.capture_enabled || self.windows.is_empty() {
            return;
        }
        let entries = self.windows[0]
            .page
            .capture()
            .store()
            .entries_since(self.download_scan_cursor);
        for entry in entries {
            self.download_scan_cursor = self.download_scan_cursor.max(entry.id);
            let is_document = entry
                .resource_type
                .map(|t| t.as_str() == "Document")
                .unwrap_or(false);
            if !is_document {
                continue;
            }
            let Some(response) = &entry.response else {
                continue;
            };
            let disposition = response.headers.iter().find(|h| {
                h.name.eq_ignore_ascii_case("content-disposition")
                    && h.value.to_lowercase().contains("attachment")
            });
            let Some(disposition) = disposition else {
                continue;
            };
            let Some(body) = &response.body else {
                continue;
            };
            let filename =
                download_filename("", Some(&disposition.value), &response.url);
            let mut record =
                self.store_download(filename, response.url.clone(), body.bytes.clone());
            record.context = self
                .current
                .and_then(|index| self.windows.get(index))
                .or_else(|| self.windows.first())
                .map(|window| window.handle.clone())
                .unwrap_or_default();
            if body.truncated {
                record.state = "truncated".to_string();
                record.error = Some(format!(
                    "captured body truncated at {} bytes (capture limit); \
                     file is incomplete",
                    body.stored_size
                ));
            }
            self.downloads.push(record);
        }
    }

    /// Drain everything the preload queued during the last command:
    /// window.open requests (real windows, named reuse, proxy map),
    /// WindowProxy actions, downloads, and clipboard writes. Runs
    /// after each command so effects are visible immediately, like
    /// a real driver. Returns true when the last window was closed
    /// by script and the session has ended.
    async fn drain_queues(&mut self) -> bool {
        for _round in 0..4 {
            let mut did_work = false;
            // One tiny evaluation per window drains every queue
            // (clipboard/downloads/opens/proxy actions). This runs
            // after every command; the previous four prelude-wrapped
            // evaluations per window cost milliseconds each time.
            let mut clipboard_changed = false;
            let mut download_requests: Vec<(String, Value)> = Vec::new();
            let mut opens: Vec<(String, Value)> = Vec::new();
            let mut actions: Vec<(String, Value)> = Vec::new();
            for window in &mut self.windows {
                let handle = window.handle.clone();
                let (changed, downloads, window_opens, proxy_actions) =
                    window.page.drain_page_queues();
                clipboard_changed |= changed;
                download_requests
                    .extend(downloads.into_iter().map(|r| (handle.clone(), r)));
                opens.extend(window_opens.into_iter().map(|o| (handle.clone(), o)));
                actions.extend(proxy_actions.into_iter().map(|a| (handle.clone(), a)));
            }
            if clipboard_changed {
                self.apply_emulation_all();
                did_work = true;
            }
            // Downloads (fetch in the source window's context).
            for (handle, request) in download_requests {
                did_work = true;
                self.process_download(&handle, &request).await;
            }
            // window.open requests.
            for (opener, open) in opens {
                did_work = true;
                let url = open
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("about:blank")
                    .to_string();
                let target = open
                    .get("target")
                    .and_then(|v| v.as_str())
                    .unwrap_or("_blank")
                    .to_string();
                let proxy_id = open
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                // Named-window reuse across the whole session.
                let existing = if target != "_blank" {
                    self.windows
                        .iter()
                        .position(|w| w.name == target)
                } else {
                    None
                };
                if let Some(index) = existing {
                    let handle = self.windows[index].handle.clone();
                    if let Some(proxy_id) = proxy_id {
                        self.proxy_handles.insert(proxy_id, handle);
                    }
                    let timeout =
                        self.timeouts.page_load_ms.map(Duration::from_millis);
                    let wait = self.wait_strategy;
                    if let Err(e) = self.windows[index]
                        .page
                        .goto(&url, timeout, wait)
                        .await
                    {
                        eprintln!(
                            "rapidon-driver: named window.open to {url} failed: {e}"
                        );
                    }
                    continue;
                }
                let name = if target == "_blank" {
                    String::new()
                } else {
                    target.clone()
                };
                match self
                    .open_named_window(&url, &name, true, Some(&opener))
                    .await
                {
                    Ok(handle) => {
                        if let Some(proxy_id) = proxy_id {
                            self.proxy_handles.insert(proxy_id, handle);
                        }
                    }
                    Err(e) => {
                        eprintln!(
                            "rapidon-driver: window.open to {url} failed: {}",
                            e.message
                        );
                        if let Some(proxy_id) = proxy_id {
                            // Map to a handle that will never exist so
                            // the proxy reports closed.
                            self.proxy_handles
                                .insert(proxy_id, "window-closed".to_string());
                        }
                    }
                }
            }
            // WindowProxy actions.
            for (source, action) in actions {
                did_work = true;
                if self.apply_proxy_action(&source, &action).await {
                    return !self.cdp_browser_context;
                }
            }
            if !did_work {
                break;
            }
        }
        self.scan_disposition_downloads();
        self.sync_all_proxies();
        self.windows.is_empty() && !self.cdp_browser_context
    }

    /// Apply one WindowProxy action. Returns true when the session
    /// ended (last window closed by script).
    async fn apply_proxy_action(&mut self, source: &str, action: &Value) -> bool {
        let id = action.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let kind = action
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let target_handle = if id == "__self__" {
            Some(source.to_string())
        } else {
            self.resolve_proxy(id)
        };
        let Some(target_handle) = target_handle else {
            return false;
        };
        let Some(index) = self.window_index(&target_handle) else {
            return false;
        };
        match kind {
            "close" => {
                // window.close() on a window script did not open is
                // ignored by browsers; a proxy close() always works.
                if id == "__self__" && !self.windows[index].script_opened {
                    return false;
                }
                let was_current = self.current == Some(index);
                self.windows.remove(index);
                if was_current {
                    self.current = None;
                } else if let Some(current) = self.current {
                    if current > index {
                        self.current = Some(current - 1);
                    }
                }
                self.windows.is_empty()
            }
            "focus" => {
                self.current = Some(index);
                false
            }
            "navigate" | "reload" => {
                let url = if kind == "reload" {
                    self.windows[index].page.url()
                } else {
                    action
                        .get("url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("about:blank")
                        .to_string()
                };
                let timeout = self.timeouts.page_load_ms.map(Duration::from_millis);
                let wait = self.wait_strategy;
                if let Err(e) = self.windows[index]
                    .page
                    .goto(&url, timeout, wait)
                    .await
                {
                    eprintln!(
                        "rapidon-driver: proxy navigate to {url} failed: {e}"
                    );
                }
                false
            }
            "write" => {
                let html = action
                    .get("html")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let url = format!(
                    "data:text/html;charset=utf-8,{}",
                    percent_encode(html)
                );
                let timeout = self.timeouts.page_load_ms.map(Duration::from_millis);
                let wait = self.wait_strategy;
                if let Err(e) = self.windows[index]
                    .page
                    .goto(&url, timeout, wait)
                    .await
                {
                    eprintln!("rapidon-driver: proxy document.write failed: {e}");
                }
                false
            }
            "postMessage" => {
                let target_origin = action
                    .get("targetOrigin")
                    .and_then(|v| v.as_str())
                    .unwrap_or("*");
                let target_url = self.windows[index].page.url();
                let target_origin_of_url = origin_of(&target_url);
                if target_origin != "*"
                    && target_origin != target_origin_of_url
                {
                    // Origin mismatch: message is dropped, per spec.
                    return false;
                }
                let source_url = self
                    .window_index(source)
                    .map(|i| self.windows[i].page.url())
                    .unwrap_or_default();
                let data = action.get("data").cloned().unwrap_or(Value::Null);
                self.windows[index].page.deliver_message(
                    &data,
                    &origin_of(&source_url),
                    Some(source),
                );
                false
            }
            "rename" => {
                if let Some(name) = action.get("name").and_then(|v| v.as_str()) {
                    self.windows[index].name = name.to_string();
                }
                false
            }
            _ => false,
        }
    }

    fn record_bidi_event(&mut self, method: &str, params: Value) {
        self.shared.record_bidi_event(method, params);
    }

    fn next_navigation_id(&self) -> String {
        format!(
            "navigation-{}",
            self.shared
                .bidi_seq
                .load(std::sync::atomic::Ordering::SeqCst)
                + 1
        )
    }

    /// navigationStarted, recorded *before* the navigation
    /// runs so subscribers see it while the command is still
    /// in flight (event polling is served off the session
    /// thread while it is busy), not after load.
    fn record_navigation_started(
        &mut self,
        context: &str,
        url: &str,
    ) -> String {
        let navigation = self.next_navigation_id();
        self.bidi_last_navigation
            .insert(context.to_string(), navigation.clone());
        self.record_bidi_event(
            "browsingContext.navigationStarted",
            json!({
                "context": context,
                "navigation": navigation,
                "url": url,
                "timestamp": now_unix_ms(),
            }),
        );
        navigation
    }

    fn record_navigation_committed_load(
        &mut self,
        context: &str,
        url: &str,
        navigation: &str,
    ) {
        let timestamp = now_unix_ms();
        for method in [
            "browsingContext.navigationCommitted",
            "browsingContext.domContentLoaded",
            "browsingContext.load",
        ] {
            self.record_bidi_event(
                method,
                json!({
                    "context": context,
                    "navigation": navigation,
                    "url": url,
                    "timestamp": timestamp,
                }),
            );
        }
    }

    fn record_navigation_finished(
        &mut self,
        context: &str,
        url: &str,
        navigation: &str,
    ) {
        self.record_navigation_committed_load(
            context, url, navigation,
        );
        // The previous document's realm is destroyed by the
        // navigation (round 9: only context close emitted
        // realmDestroyed, so navigate/reload subscribers
        // timed out). Recorded before the new realmCreated
        // so generation numbering stays old-then-new.
        self.record_bidi_event(
            "script.realmDestroyed",
            json!({
                "realm": bidi::realm_id(context),
                "context": context,
            }),
        );
        self.record_bidi_event(
            "script.realmCreated",
            json!({
                "realm": bidi::realm_id(context),
                "origin": origin_of(url),
                "type": "window",
                "context": context,
                "sandbox": Value::Null,
            }),
        );
    }

    fn record_navigation_events(
        &mut self,
        context: &str,
        url: &str,
    ) -> String {
        let navigation =
            self.record_navigation_started(context, url);
        self.record_navigation_finished(context, url, &navigation);
        navigation
    }

    /// Install the round-5 page hooks into the current document:
    /// BiDi preload scripts, the console/error log hook (when
    /// enabled) and the WebAuthn polyfill (when an authenticator is
    /// registered). Each hook is idempotent in-page.
    /// JS that makes the document observe this window's real
    /// headless geometry: outerWidth/outerHeight/screenX/
    /// screenY track the classic window rect, `fullScreen`
    /// tracks the fullscreen state, document.hidden/
    /// visibilityState track minimized, and
    /// navigator.webdriver is true (this is an automation
    /// driver; the W3C webdriver-active flag). The engine's
    /// own outer* values are the emulated screen size, which
    /// would make every window read as maximized.
    fn geometry_script(&self, index: usize) -> String {
        let window = &self.windows[index];
        let (width, height) = window.page.viewport();
        let (x, y) = self
            .window_positions
            .get(&window.handle)
            .copied()
            .unwrap_or((0, 0));
        // Driver-internal injection: pristine intrinsics, so a
        // page that replaced Object.defineProperty neither
        // breaks the getters nor observes the command.
        format!(
            "var __swap = window.__rapidon_swap_intrinsics; \
             if (__swap) __swap(true); \
             try {{ \
             window.__rapidon_window_geometry = \
               {{x:{x}, y:{y}, width:{}, height:{}, \
                 fullscreen:{}, minimized:{}}}; \
             if (!window.__rapidon_geometry_installed) {{ \
               window.__rapidon_geometry_installed = \
                 {{json: (typeof JSON !== 'undefined' && \
                          JSON.stringify) || null}}; \
               var g = function() {{ \
                 return window.__rapidon_window_geometry; }}; \
               var def = function(obj, prop, fn) {{ \
                 try {{ Object.defineProperty(obj, prop, \
                   {{get: fn, configurable: true}}); }} catch (e) {{}} }}; \
               def(window, 'outerWidth', function() {{ return g().width; }}); \
               def(window, 'outerHeight', function() {{ return g().height; }}); \
               def(window, 'screenX', function() {{ return g().x; }}); \
               def(window, 'screenY', function() {{ return g().y; }}); \
               def(window, 'fullScreen', function() {{ return !!g().fullscreen; }}); \
               def(document, 'hidden', function() {{ return !!g().minimized; }}); \
               def(document, 'visibilityState', function() {{ \
                 return g().minimized ? 'hidden' : 'visible'; }}); \
               def(navigator, 'webdriver', function() {{ return true; }}); \
             }} \
             }} finally {{ if (__swap) __swap(false); }} \
             return null;",
            width as i64,
            height as i64,
            window.state == WindowState::Fullscreen,
            window.state == WindowState::Minimized,
        )
    }

    async fn apply_geometry(&mut self, index: usize) {
        if index >= self.windows.len() {
            return;
        }
        let script = self.geometry_script(index);
        let page = &mut self.windows[index].page;
        if !page.has_js() && page.ensure_js().await.is_err() {
            return;
        }
        if page.execute_sync(&script, &json!([])).await.is_ok() {
            self.windows[index].geometry_dirty = false;
        }
    }

    async fn inject_page_hooks(&mut self) {
        let Some(index) = self.current else { return };
        self.inject_page_hooks_into(index).await;
    }

    /// Push the session's BiDi preload scripts into every
    /// window's engine preload, so they run before page
    /// scripts on the next navigation (round 9
    /// verification). The post-load injection in
    /// inject_page_hooks_into stays for a new window's
    /// first document; the per-document guard in
    /// preload_apply_script prevents a double run.
    fn sync_preload_scripts(&mut self) {
        for window in &mut self.windows {
            let context = window.handle.clone();
            let scripts: Vec<String> = self
                .preload_scripts
                .iter()
                .filter(|preload| {
                    preload.contexts.is_empty()
                        || preload.contexts.contains(&context)
                })
                .map(|preload| {
                    bidi::preload_apply_script(
                        &preload.id,
                        &preload.declaration,
                        &preload.args,
                    )
                })
                .collect();
            window.page.set_extra_preload_scripts(scripts);
        }
    }

    async fn inject_page_hooks_into(&mut self, index: usize) {
        if index >= self.windows.len() {
            return;
        }
        let context = self.windows[index].handle.clone();
        let mut scripts: Vec<String> = Vec::new();
        // Window geometry getters for the new document.
        scripts.push(self.geometry_script(index));
        // Which user context this document belongs to (round
        // 100% C1: per-user-context permission states).
        scripts.push(format!(
            "window.__rapidon_user_context = {}; return null;",
            serde_json::to_string(&self.windows[index].user_context)
                .unwrap()
        ));
        if self.log_hook_enabled {
            scripts.push(bidi::LOG_HOOK_JS.to_string());
        }
        if !self.authenticators.lock().unwrap().is_empty() {
            scripts.push(webauthn::polyfill_script(
                &self.driver_base.clone(),
                &self.session_id.clone(),
            ));
        }
        for preload in &self.preload_scripts {
            if preload.contexts.is_empty() || preload.contexts.contains(&context) {
                scripts.push(bidi::preload_apply_script(
                    &preload.id,
                    &preload.declaration,
                    &preload.args,
                ));
            }
        }
        // Layered emulation overrides for this window (round
        // 100% C1), re-applied into every new document.
        {
            let user_agent = self.effective_override("userAgent", index);
            let client_hints =
                self.effective_override("clientHints", index);
            let geo_error =
                self.effective_override("geolocationError", index);
            if user_agent.is_some()
                || client_hints.is_some()
                || geo_error.is_some()
            {
                // Effective UA or the browser default, never
                // null (see apply_overrides_to).
                let ua = user_agent
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| self.browser.user_agent());
                scripts.push(bidi::emulation_override_script(
                    Some(&ua),
                    client_hints.as_ref(),
                    geo_error.as_ref(),
                ));
            }
        }
        if scripts.is_empty() {
            return;
        }
        let page = &mut self.windows[index].page;
        if !page.has_js() {
            if page.ensure_js().await.is_err() {
                return;
            }
        }
        for script in scripts {
            let _ = page.execute_sync(&script, &json!([])).await;
        }
        self.windows[index].geometry_dirty = false;
    }

    fn with_authenticator<T>(
        &self,
        id: &str,
        apply: impl FnOnce(&mut webauthn::Authenticator) -> T,
    ) -> Result<T, WdError> {
        let mut store = self.authenticators.lock().unwrap();
        let authenticator = store
            .iter_mut()
            .find(|auth| auth.id == id)
            .ok_or_else(|| {
                WdError::invalid_argument(format!(
                    "no virtual authenticator with id {id:?}"
                ))
            })?;
        Ok(apply(authenticator))
    }

    /// Drain console/error entries queued by the log hook in every
    /// window into the browser log + BiDi event stream.
    async fn drain_browser_log(&mut self) {
        if !self.log_hook_enabled {
            return;
        }
        let mut drained: Vec<(String, Value)> = Vec::new();
        for window in &mut self.windows {
            if !window.page.has_js() {
                continue;
            }
            let handle = window.handle.clone();
            if let Ok(Value::Array(entries)) = window
                .page
                .execute_sync(
                    "const q = window.__rapidonLogQueue || []; \
                     window.__rapidonLogQueue = []; return q;",
                    &json!([]),
                )
                .await
            {
                for entry in entries {
                    drained.push((handle.clone(), entry));
                }
            }
        }
        for (context, entry) in drained {
            let level = entry
                .get("level")
                .and_then(|v| v.as_str())
                .unwrap_or("info")
                .to_string();
            let text = entry
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let timestamp = entry
                .get("timestamp")
                .and_then(|v| v.as_u64())
                .unwrap_or_else(now_unix_ms);
            let kind = entry
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("console")
                .to_string();
            self.browser_log.push(json!({
                "level": match level.as_str() {
                    "error" => "SEVERE",
                    "warning" => "WARNING",
                    "debug" => "DEBUG",
                    _ => "INFO",
                },
                "message": text,
                "timestamp": timestamp,
                "source": "console-api",
            }));
            if self.browser_log.len() > 1000 {
                let excess = self.browser_log.len() - 1000;
                self.browser_log.drain(..excess);
            }
            let mut params = json!({
                "level": level,
                "text": text,
                "timestamp": timestamp,
                "type": kind,
                "source": {
                    "realm": bidi::realm_id(&context),
                    "context": context,
                },
            });
            if kind == "console" {
                params["method"] = entry
                    .get("method")
                    .cloned()
                    .unwrap_or(json!("log"));
                // Real serialized args + call stack from the
                // hook (round 9); empty only for entries an
                // older document queued without them.
                params["args"] = entry
                    .get("args")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                if let Some(stack) = entry.get("stackTrace") {
                    params["stackTrace"] = stack.clone();
                }
            } else {
                params["stackTrace"] = entry
                    .get("stackTrace")
                    .cloned()
                    .unwrap_or_else(|| json!({"callFrames": []}));
            }
            self.record_bidi_event("log.entryAdded", params);
        }
    }

    /// Detect page-initiated changes (contexts, URLs, alerts,
    /// downloads, captured network exchanges, log entries) and
    /// record them as BiDi events; return events after `after`.
    async fn bidi_poll(&mut self, after: u64) -> Value {
        self.shared.drain_dialog_log();
        self.shared.drain_paused_events();
        self.drain_browser_log().await;

        // Worker realms + history queued by the preload
        // hook, throttled (see last_queue_drain).
        let drain_queues = self
            .last_queue_drain
            .map(|at| at.elapsed() >= Duration::from_millis(400))
            .unwrap_or(true);
        if drain_queues {
            self.last_queue_drain = Some(std::time::Instant::now());
        }
        if drain_queues {
            let mut queued: Vec<(String, String, Value)> = Vec::new();
            let mut history_queued: Vec<(String, String, Value)> =
                Vec::new();
            for window in &mut self.windows {
                if !window.page.has_js() {
                    continue;
                }
                if let Ok(value) = window
                    .page
                    .execute_sync(
                        "var q = window.__rapidon_worker_queue || []; \
                         window.__rapidon_worker_queue = []; \
                         var h = window.__rapidon_history_queue || []; \
                         window.__rapidon_history_queue = []; \
                         return {workers: q, history: h};",
                        &json!([]),
                    )
                    .await
                {
                    if let Value::Array(items) =
                        value.get("workers").cloned().unwrap_or(Value::Null)
                    {
                        for item in items {
                            queued.push((
                                window.handle.clone(),
                                window.user_context.clone(),
                                item,
                            ));
                        }
                    }
                    if let Value::Array(items) =
                        value.get("history").cloned().unwrap_or(Value::Null)
                    {
                        for item in items {
                            history_queued.push((
                                window.handle.clone(),
                                window.user_context.clone(),
                                item,
                            ));
                        }
                    }
                }
            }
            for (context, user_context, item) in queued {
                let kind = item
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let local = item
                    .get("localId")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                if kind == "created" {
                    self.next_worker_realm += 1;
                    let realm = format!(
                        "worker-realm-{}",
                        self.next_worker_realm
                    );
                    let record = json!({
                        "realm": realm,
                        "origin": item.get("url").cloned()
                            .unwrap_or(Value::Null),
                        "type": item.get("type").cloned()
                            .unwrap_or(Value::Null),
                        "owners": [bidi::realm_id(&context)],
                        "context": context,
                        "userContext": user_context,
                        "_localId": local,
                    });
                    self.bidi_worker_realms.push(record.clone());
                    let mut params = record;
                    if let Value::Object(map) = &mut params {
                        map.remove("_localId");
                        map.insert(
                            "__rapidonWorkerRealm".to_string(),
                            json!(true),
                        );
                    }
                    self.record_bidi_event(
                        "script.realmCreated",
                        params,
                    );
                } else if kind == "destroyed" {
                    if let Some(position) = self
                        .bidi_worker_realms
                        .iter()
                        .position(|record| {
                            record
                                .get("context")
                                .and_then(|v| v.as_str())
                                == Some(context.as_str())
                                && record
                                    .get("_localId")
                                    .and_then(|v| v.as_u64())
                                    == Some(local)
                        })
                    {
                        let record =
                            self.bidi_worker_realms.remove(position);
                        self.record_bidi_event(
                            "script.realmDestroyed",
                            json!({
                                "realm": record.get("realm")
                                    .cloned()
                                    .unwrap_or(Value::Null),
                                "context": context,
                                "userContext": user_context,
                                "__rapidonWorkerRealm": true,
                            }),
                        );
                    }
                }
            }
            for (context, user_context, item) in history_queued {
                let kind = item
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let url = item
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if kind == "history" {
                    self.bidi_history_suppress
                        .insert(context.clone(), url.clone());
                    self.record_bidi_event(
                        "browsingContext.historyUpdated",
                        json!({
                            "context": context,
                            "url": url,
                            "timestamp": now_unix_ms(),
                            "userContext": user_context,
                        }),
                    );
                } else if kind == "document-close" {
                    let navigation = match self
                        .bidi_last_navigation
                        .get(&context)
                    {
                        Some(existing) => existing.clone(),
                        None => {
                            let minted = self.next_navigation_id();
                            self.bidi_last_navigation
                                .insert(context.clone(), minted.clone());
                            minted
                        }
                    };
                    let timestamp = now_unix_ms();
                    for method in [
                        "browsingContext.domContentLoaded",
                        "browsingContext.load",
                    ] {
                        self.record_bidi_event(
                            method,
                            json!({
                                "context": context,
                                "navigation": navigation,
                                "url": url,
                                "timestamp": timestamp,
                                "userContext": user_context,
                            }),
                        );
                    }
                }
            }
        }

        // Context created/destroyed + URL changes, for
        // top-level windows and their child frames alike.
        let snapshot = self.build_bidi_snapshot();
        let previous = std::mem::replace(
            &mut self.bidi_context_snapshot,
            snapshot.clone(),
        );
        if !previous.is_empty() || after > 0 {
            for entry in &snapshot {
                let context = &entry.context;
                match previous
                    .iter()
                    .find(|old| old.context == entry.context)
                {
                    None => {
                        // A child context is created on
                        // about:blank; its planned navigation
                        // (if any) commits after.
                        let created_url = if entry.parent.is_some()
                            || entry.planned_navigation
                        {
                            "about:blank"
                        } else {
                            entry.url.as_str()
                        };
                        self.record_bidi_event(
                            "browsingContext.contextCreated",
                            json!({
                                "context": context,
                                "url": created_url,
                                "parent": entry.parent,
                                "userContext": entry.user_context,
                                "clientWindow": entry.client_window,
                                "originalOpener": entry.original_opener,
                                "hasPlannedNavigation":
                                    entry.planned_navigation,
                            }),
                        );
                        if entry.parent.is_none()
                            || !entry.realm_key.is_empty()
                        {
                            self.record_bidi_event(
                                "script.realmCreated",
                                json!({
                                    "realm": bidi::realm_id(context),
                                    "origin": entry.origin,
                                    "type": "window",
                                    "context": context,
                                    "userContext": entry.user_context,
                                    "sandbox": Value::Null,
                                }),
                            );
                        }
                        if entry.parent.is_some()
                            && entry.planned_navigation
                        {
                            // Planned child navigation: started
                            // now; committed/load when the realm
                            // appears, failed if it never does
                            // (CSP/X-Frame-Options block).
                            let nav_url =
                                if entry.planned_url.is_empty() {
                                    entry.url.clone()
                                } else {
                                    entry.planned_url.clone()
                                };
                            let navigation = self
                                .record_navigation_started(
                                    context, &nav_url,
                                );
                            self.bidi_child_nav.insert(
                                context.clone(),
                                format!(
                                    "started:{navigation}:{nav_url}"
                                ),
                            );
                            self.bidi_child_nav_since.insert(
                                context.clone(),
                                now_unix_ms(),
                            );
                            if !entry.realm_key.is_empty()
                                && entry.url != "about:blank"
                            {
                                self.record_navigation_committed_load(
                                    context,
                                    &entry.url,
                                    &navigation,
                                );
                                self.bidi_child_nav.insert(
                                    context.clone(),
                                    format!(
                                        "done:{navigation}:{}",
                                        entry.url
                                    ),
                                );
                            }
                        } else if entry.parent.is_some()
                            && (entry.url != "about:blank"
                                || !entry.planned_navigation)
                        {
                            self.record_bidi_event(
                                "browsingContext.load",
                                json!({
                                    "context": context,
                                    "navigation": Value::Null,
                                    "url": entry.url,
                                    "timestamp": now_unix_ms(),
                                }),
                            );
                        }
                    }
                    Some(old)
                        if old.url != entry.url
                            || old.realm_key != entry.realm_key =>
                    {
                        let fragment_only = old.realm_key
                            == entry.realm_key
                            && old.url.split('#').next()
                                == entry.url.split('#').next();
                        // A queued pushState/replaceState
                        // already reported historyUpdated for
                        // this URL: no fragmentNavigated and no
                        // second historyUpdated from the diff.
                        let suppressed = self
                            .bidi_history_suppress
                            .get(context)
                            .map(|url| url == &entry.url)
                            .unwrap_or(false);
                        if suppressed {
                            self.bidi_history_suppress
                                .remove(context);
                        } else if fragment_only {
                            // Fragment navigations carry a
                            // navigation id (round 9: null
                            // failed assert_navigation_info).
                            let navigation =
                                self.next_navigation_id();
                            self.bidi_last_navigation.insert(
                                context.clone(),
                                navigation.clone(),
                            );
                            self.record_bidi_event(
                                "browsingContext.fragmentNavigated",
                                json!({
                                    "context": context,
                                    "navigation": navigation,
                                    "url": entry.url,
                                    "timestamp": now_unix_ms(),
                                }),
                            );
                        } else if old.realm_key != entry.realm_key
                            && !entry.realm_key.is_empty()
                        {
                            // A new document committed (page-
                            // initiated navigation, link click,
                            // location assignment, frame src):
                            // started/committed/dom/load with
                            // one navigation id, plus the new
                            // realm. A child whose planned
                            // navigation was already reported
                            // reuses that id.
                            let prior = self
                                .bidi_child_nav
                                .get(context)
                                .cloned()
                                .unwrap_or_default();
                            let navigation = if let Some(rest) =
                                prior.strip_prefix("started:")
                            {
                                rest.split(':')
                                    .next()
                                    .unwrap_or_default()
                                    .to_string()
                            } else {
                                self.record_navigation_started(
                                    context, &entry.url,
                                )
                            };
                            // Old document's realm destroyed
                            // before the new one is created
                            // (round 9), when there was one.
                            if !old.realm_key.is_empty()
                                || old.parent.is_none()
                            {
                                self.record_bidi_event(
                                    "script.realmDestroyed",
                                    json!({
                                        "realm": bidi::realm_id(context),
                                        "context": context,
                                        "userContext": entry.user_context,
                                    }),
                                );
                            }
                            self.record_bidi_event(
                                "script.realmCreated",
                                json!({
                                    "realm": bidi::realm_id(context),
                                    "origin": entry.origin,
                                    "type": "window",
                                    "context": context,
                                    "userContext": entry.user_context,
                                    "sandbox": Value::Null,
                                }),
                            );
                            let timestamp = now_unix_ms();
                            for method in [
                                "browsingContext.navigationCommitted",
                                "browsingContext.domContentLoaded",
                                "browsingContext.load",
                            ] {
                                self.record_bidi_event(
                                    method,
                                    json!({
                                        "context": context,
                                        "navigation": navigation,
                                        "url": entry.url,
                                        "timestamp": timestamp,
                                    }),
                                );
                            }
                            self.bidi_child_nav.insert(
                                context.clone(),
                                format!(
                                    "done:{navigation}:{}",
                                    entry.url
                                ),
                            );
                        } else if entry.parent.is_some()
                            && entry.realm_key.is_empty()
                        {
                            // Planned child navigation never
                            // committed a realm: blocked
                            // (CSP/X-Frame-Options) or failed.
                            let prior = self
                                .bidi_child_nav
                                .get(context)
                                .cloned()
                                .unwrap_or_default();
                            if let Some(rest) =
                                prior.strip_prefix("started:")
                            {
                                let mut parts =
                                    rest.splitn(2, ':');
                                let navigation = parts
                                    .next()
                                    .unwrap_or_default()
                                    .to_string();
                                let nav_url = parts
                                    .next()
                                    .unwrap_or_default()
                                    .to_string();
                                self.record_bidi_event(
                                    "browsingContext.navigationFailed",
                                    json!({
                                        "context": context,
                                        "navigation": navigation,
                                        "url": nav_url,
                                        "timestamp": now_unix_ms(),
                                    }),
                                );
                                self.bidi_child_nav.insert(
                                    context.clone(),
                                    format!(
                                        "failed:{navigation}:{nav_url}"
                                    ),
                                );
                            }
                        } else {
                            // Same document, URL changed:
                            // pushState/replaceState history
                            // update (no load, no navigation
                            // id).
                            self.record_bidi_event(
                                "browsingContext.historyUpdated",
                                json!({
                                    "context": context,
                                    "url": entry.url,
                                    "timestamp": now_unix_ms(),
                                }),
                            );
                        }
                    }
                    _ => {
                        // A planned child navigation reported
                        // as started: finish it when its realm
                        // is present (srcdoc/about:blank
                        // documents never change URL), or fail
                        // it when no realm appears within a
                        // second (blocked iframe stays
                        // about:blank; a merely slow frame gets
                        // the grace period).
                        if entry.parent.is_some()
                            && entry.planned_navigation
                        {
                            let prior = self
                                .bidi_child_nav
                                .get(context)
                                .cloned()
                                .unwrap_or_default();
                            if let Some(rest) =
                                prior.strip_prefix("started:")
                            {
                                let mut parts =
                                    rest.splitn(2, ':');
                                let navigation = parts
                                    .next()
                                    .unwrap_or_default()
                                    .to_string();
                                let nav_url = parts
                                    .next()
                                    .unwrap_or_default()
                                    .to_string();
                                if !entry.realm_key.is_empty() {
                                    self.record_navigation_committed_load(
                                        context,
                                        &entry.url,
                                        &navigation,
                                    );
                                    self.bidi_child_nav.insert(
                                        context.clone(),
                                        format!(
                                            "done:{navigation}:{}",
                                            entry.url
                                        ),
                                    );
                                } else if now_unix_ms()
                                    .saturating_sub(
                                        self.bidi_child_nav_since
                                            .get(context)
                                            .copied()
                                            .unwrap_or(0),
                                    )
                                    >= 1000
                                {
                                    self.record_bidi_event(
                                        "browsingContext.navigationFailed",
                                        json!({
                                            "context": context,
                                            "navigation": navigation,
                                            "url": nav_url,
                                            "timestamp": now_unix_ms(),
                                        }),
                                    );
                                    self.bidi_child_nav.insert(
                                        context.clone(),
                                        format!(
                                            "failed:{navigation}:{nav_url}"
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            // Destroyed: one contextDestroyed per removed
            // subtree root, carrying its children nested
            // (descendants get no separate event); every
            // destroyed realm still gets realmDestroyed.
            let destroyed: Vec<&BidiContextSnapshot> = previous
                .iter()
                .filter(|entry| {
                    !snapshot
                        .iter()
                        .any(|current| current.context == entry.context)
                })
                .collect();
            fn destroyed_info(
                previous: &[BidiContextSnapshot],
                entry: &BidiContextSnapshot,
                is_root: bool,
            ) -> Value {
                let children: Vec<Value> = previous
                    .iter()
                    .filter(|child| {
                        child.parent.as_deref()
                            == Some(entry.context.as_str())
                    })
                    .map(|child| destroyed_info(previous, child, false))
                    .collect();
                let mut info = json!({
                    "context": entry.context,
                    "url": entry.url,
                    "children": children,
                    "userContext": entry.user_context,
                    "clientWindow": entry.client_window,
                    "originalOpener": entry.original_opener,
                    "hasPlannedNavigation": false,
                });
                if is_root {
                    info.as_object_mut().unwrap().insert(
                        "parent".to_string(),
                        json!(entry.parent),
                    );
                }
                info
            }
            for entry in &destroyed {
                let parent_destroyed = entry.parent.as_ref().is_some_and(
                    |parent| {
                        destroyed
                            .iter()
                            .any(|other| &other.context == parent)
                    },
                );
                if !parent_destroyed {
                    self.record_bidi_event(
                        "browsingContext.contextDestroyed",
                        destroyed_info(&previous, entry, true),
                    );
                }
                if entry.parent.is_none() || !entry.realm_key.is_empty()
                {
                    // Context/userContext included (round 9):
                    // without them the event looked
                    // session-wide and leaked into scoped
                    // subscriptions for other contexts.
                    self.record_bidi_event(
                        "script.realmDestroyed",
                        json!({
                            "realm": bidi::realm_id(&entry.context),
                            "context": entry.context,
                            "userContext": entry.user_context,
                        }),
                    );
                }
            }
        }

        // User prompt opened/closed (current window). Dialogs
        // triggered by a command are recorded by the HTTP layer
        // (session thread is frozen in JS); this catches dialogs
        // opened by page timers while the session is idle.
        let pending = self.shared.dialog_handle().and_then(|h| h.pending());
        match &pending {
            Some(dialog) => {
                self.shared.record_prompt_opened(
                                &dialog.kind,
                                &dialog.message,
                                &dialog.default_value,
                                &dialog.owner,
                            );
            }
            None => {
                let accepted = self
                    .shared
                    .prompt_accepted
                    .load(std::sync::atomic::Ordering::SeqCst);
                self.shared.record_prompt_closed(accepted);
            }
        }

        // Downloads.
        if self.downloads.len() > self.bidi_download_cursor {
            let context = self
                .current
                .and_then(|index| self.windows.get(index))
                .map(|window| window.handle.clone())
                .unwrap_or_default();
            for record in self.downloads[self.bidi_download_cursor..].to_vec() {
                let context = if record.context.is_empty() {
                    context.clone()
                } else {
                    record.context.clone()
                };
                self.record_bidi_event(
                    "browsingContext.downloadWillBegin",
                    json!({
                        "context": context,
                        "navigation": Value::Null,
                        "url": record.url,
                        "suggestedFilename": record.filename,
                        "timestamp": record.at_unix_ms,
                    }),
                );
                self.record_bidi_event(
                    "browsingContext.downloadEnd",
                    json!({
                        "context": context,
                        "navigation": Value::Null,
                        "url": record.url,
                        "status": if record.state == "complete" {
                            "complete"
                        } else {
                            "canceled"
                        },
                        "filepath": if record.path.is_empty() {
                            Value::Null
                        } else {
                            json!(record.path)
                        },
                        "timestamp": record.at_unix_ms,
                    }),
                );
            }
            self.bidi_download_cursor = self.downloads.len();
        }

        // Network events from the capture stores (completed
        // and failed exchanges, round 9). Incremental only:
        // entries_since(cursor) clones just the new
        // exchanges. Serializing the whole store (up to
        // 2,000 entries with bodies) on every 50ms poll
        // saturated the session thread after a few hundred
        // WPT cases and cascaded into timeouts — the
        // cumulative hang. Fields the capture does not know
        // stay absent/zero, never invented. Every distinct
        // store is harvested: one per user-context profile,
        // not just windows[0]'s.
        if self.capture_enabled && !self.windows.is_empty() {
            let mut stores: Vec<(
                usize,
                std::sync::Arc<rapidon_engine::CaptureState>,
                String,
                String,
            )> = Vec::new();
            for window in &self.windows {
                let capture = window.page.capture().clone();
                let key = std::sync::Arc::as_ptr(&capture) as usize;
                if !stores.iter().any(|(k, _, _, _)| *k == key) {
                    stores.push((
                        key,
                        capture,
                        window.handle.clone(),
                        window.user_context.clone(),
                    ));
                }
            }
            for (store_key, capture, fallback_context, fallback_user)
                in stores
            {
                let cursor = self
                    .bidi_capture_cursor
                    .get(&store_key)
                    .copied()
                    .unwrap_or(0);
                let entries =
                    capture.store().entries_since(cursor);
                for entry in entries {
                        let cursor = self
                            .bidi_capture_cursor
                            .entry(store_key)
                            .or_insert(0);
                        *cursor = (*cursor).max(entry.id);
                        // Attribute to the issuing tab (round 9),
                        // not whichever window is current at poll
                        // time; fall back to the store's first
                        // window only when the page is unknown.
                        let (context, user_context) = capture
                            .page_id_for_entry(entry.id)
                            .and_then(|page_id| {
                                self.windows
                                    .iter()
                                    .find(|w| w.page.page_id() == page_id)
                                    .map(|w| {
                                        (w.handle.clone(), w.user_context.clone())
                                    })
                            })
                            .unwrap_or_else(|| {
                                (fallback_context.clone(), fallback_user.clone())
                            });
                        let timestamp = entry.started_at_unix_ms;
                        let header_values = |headers: &[rapidon_engine::NameValue]| -> Vec<Value> {
                            headers
                                .iter()
                                .map(|header| {
                                    json!({
                                        "name": header.name,
                                        "value": {
                                            "type": "string",
                                            "value": header.value,
                                        },
                                    })
                                })
                                .collect()
                        };
                        // Request cookies from the Cookie header (the
                        // jar attributes are not on the wire; domain
                        // is the request host, the rest defaults the
                        // spec shape requires).
                        let host = entry
                            .request
                            .url
                            .split("://")
                            .nth(1)
                            .unwrap_or("")
                            .split(['/', ':', '?', '#'])
                            .next()
                            .unwrap_or("")
                            .to_string();
                        let mut cookies: Vec<Value> = Vec::new();
                        for header in &entry.request.headers {
                            if header.name.eq_ignore_ascii_case("cookie") {
                                for pair in header.value.split(';') {
                                    if let Some((name, value)) =
                                        pair.trim().split_once('=')
                                    {
                                        cookies.push(json!({
                                            "name": name.trim(),
                                            "value": {
                                                "type": "string",
                                                "value": value.trim(),
                                            },
                                            "domain": host,
                                            "path": "/",
                                            "size": name.trim().len()
                                                + value.trim().len(),
                                            "httpOnly": false,
                                            "secure": entry.request.url
                                                .starts_with("https://"),
                                            "sameSite": "none",
                                        }));
                                    }
                                }
                            }
                        }
                        let timings = entry.timings.as_ref();
                        let part = |value: Option<f64>| value.unwrap_or(0.0);
                        let (blocked, dns, connect, ssl, receive, total) =
                            match timings {
                                Some(t) => (
                                    part(t.blocked),
                                    part(t.dns),
                                    part(t.connect),
                                    part(t.ssl),
                                    part(t.receive),
                                    part(t.total),
                                ),
                                None => (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
                            };
                        let destination = match entry
                            .resource_type
                            .as_ref()
                            .map(|kind| format!("{kind:?}"))
                            .as_deref()
                        {
                            Some("Document") => "document",
                            Some("Script") => "script",
                            Some("Stylesheet") => "style",
                            Some("Image") => "image",
                            Some("Font") => "font",
                            _ => "",
                        };
                        let initiator_type = entry
                            .initiator
                            .as_ref()
                            .and_then(|initiator| initiator.kind.clone());
                        // An intercept-paused request already
                        // emitted its early events at pause
                        // time; reuse its request id and skip
                        // those methods here.
                        let paused_match = {
                            let mut emitted =
                                self.shared.paused_emitted.lock().unwrap();
                            emitted
                                .iter()
                                .position(|(ctx, url, method, _, _)| {
                                    ctx == &context
                                        && url == &entry.request.url
                                        && method == &entry.request.method
                                })
                                .map(|index| emitted.remove(index))
                        };
                        let (paused_request_id, paused_methods) =
                            match paused_match {
                                Some((_, _, _, id, methods)) => {
                                    (Some(id), methods)
                                }
                                None => (None, Vec::new()),
                            };
                        let request_data = json!({
                            "request": paused_request_id.unwrap_or_else(|| format!("request-{store_key:x}-{}", entry.id)),
                            "url": entry.request.url,
                            "method": entry.request.method,
                            "headers": header_values(&entry.request.headers),
                            "cookies": cookies,
                            "headersSize": entry.request.headers.iter()
                                .map(|h| h.name.len() + h.value.len() + 4)
                                .sum::<usize>(),
                            "bodySize": entry.request.body.as_ref()
                                .map(|body| body.original_size
                                    .unwrap_or(body.stored_size)),
                            "timings": {
                                "timeOrigin": timestamp,
                                "requestTime": 0,
                                "redirectStart": 0,
                                "redirectEnd": 0,
                                "fetchStart": blocked,
                                "dnsStart": blocked,
                                "dnsEnd": blocked + dns,
                                "connectStart": blocked + dns,
                                "connectEnd": blocked + dns + connect,
                                "tlsStart": blocked + dns + connect,
                                "tlsEnd": blocked + dns + connect + ssl,
                                "requestStart": blocked + dns + connect + ssl,
                                "responseStart": (total - receive).max(0.0),
                                "responseEnd": entry.duration_ms,
                            },
                            "destination": destination,
                            "initiatorType": initiator_type,
                            "initiator": {
                                "type": initiator_type
                                    .clone()
                                    .unwrap_or_else(|| "other".to_string()),
                            },
                        });
                        // Each phase carries its own timestamp:
                        // responseStarted at headers time
                        // (total - receive), responseCompleted /
                        // fetchError at completion -- not the
                        // request-start time copied to all three.
                        let completed_offset = if total > 0.0 {
                            total
                        } else {
                            entry.duration_ms
                        };
                        let started_offset = if total > 0.0 {
                            (total - receive).max(0.0)
                        } else {
                            completed_offset
                        };
                        let base = |extra: Value,
                                    offset_ms: f64|
                         -> Value {
                            let mut params = json!({
                                "context": context,
                                "userContext": user_context,
                                "navigation": Value::Null,
                                "redirectCount": 0,
                                "request": request_data.clone(),
                                "timestamp": timestamp
                                    + offset_ms.round() as u64,
                                "isBlocked": false,
                            });
                            if let (Some(object), Some(extra)) =
                                (params.as_object_mut(), extra.as_object())
                            {
                                for (key, value) in extra {
                                    object.insert(key.clone(), value.clone());
                                }
                            }
                            params
                        };
                        if !paused_methods
                            .contains(&"network.beforeRequestSent")
                        {
                            self.record_bidi_event(
                                "network.beforeRequestSent",
                                base(json!({}), 0.0),
                            );
                        }
                        match &entry.response {
                            Some(response) => {
                                let body_size = response
                                    .body
                                    .as_ref()
                                    .map(|body| body.stored_size)
                                    .unwrap_or(0);
                                let response_data = json!({
                                    "url": response.url,
                                    "protocol": response.http_version.to_ascii_lowercase(),
                                    "status": response.status,
                                    "statusText": status_text(
                                        response.status,
                                    ),
                                    "fromCache": false,
                                    "headers": header_values(
                                        &response.headers,
                                    ),
                                    "mimeType": response.mime_type
                                        .clone()
                                        .unwrap_or_default(),
                                    "bytesReceived": body_size,
                                    "headersSize": response.headers.iter()
                                        .map(|h| {
                                            h.name.len() + h.value.len() + 4
                                        })
                                        .sum::<usize>(),
                                    "bodySize": body_size,
                                    "content": {"size": body_size},
                                });
                                for (method, offset) in [
                                    ("network.responseStarted",
                                     started_offset),
                                    ("network.responseCompleted",
                                     completed_offset),
                                ] {
                                    if paused_methods.contains(&method) {
                                        continue;
                                    }
                                    self.record_bidi_event(
                                        method,
                                        base(json!({
                                            "response": response_data.clone(),
                                        }), offset),
                                    );
                                }
                            }
                            None => {
                                self.record_bidi_event(
                                    "network.fetchError",
                                    base(json!({
                                        "errorText": entry.error.clone()
                                            .unwrap_or_else(|| {
                                                "no response recorded for \
                                                 this request"
                                                    .to_string()
                                            }),
                                    }), completed_offset),
                                );
                            }
                        }
                }
            }
        }

        self.shared.drain_bidi_events(after)
    }

    fn require_capture(&self) -> Result<(), WdError> {
        if self.capture_enabled {
            Ok(())
        } else {
            Err(WdError::invalid_argument(
                "network capture is disabled for this session; create it with \
                 rapidon:options.captureNetwork=true",
            ))
        }
    }

    /// Returns (result, close_session).
    /// Publish window handles / timeouts to the shared mirrors
    /// that prompt-exempt commands read off-thread while a modal
    /// dialog freezes this thread.
    fn sync_shared_mirrors(&self) {
        *self.shared.window_handles.lock().unwrap() = self
            .windows
            .iter()
            .map(|window| window.handle.clone())
            .collect();
        *self.shared.timeouts.lock().unwrap() = self.timeouts.clone();
        // Keep the current-context mirror exact after every op:
        // a switch back from a closed window must repopulate it
        // immediately, or off-thread alert commands would wrongly
        // report `no such window` until the next queued command.
        match self.current.and_then(|index| self.windows.get(index)) {
            Some(window) => {
                *self.shared.current_context.lock().unwrap() =
                    window.handle.clone();
            }
            None => {
                self.shared.current_context.lock().unwrap().clear();
            }
        }
    }

    async fn handle(&mut self, mut op: Op) -> (WdResult, bool) {
        if let Op::ExecuteSync { args, .. } | Op::ExecuteAsync { args, .. } = &mut op {
            normalize_script_args(args);
        }
        // Label each page's dialogs with the context that owns
        // them, so userPromptOpened names the raising context
        // even when another window is current by record time.
        for window in &self.windows {
            window.page.set_dialog_owner(&window.handle);
        }
        let op_context = match &op {
            Op::BiDiNavigate { context, .. }
            | Op::BiDiReload { context, .. }
            | Op::BiDiTraverse { context, .. }
            | Op::BiDiCloseContext { context, .. }
            | Op::BiDiEvaluate { context, .. }
            | Op::BiDiActions { context, .. }
            | Op::BiDiActivate { context }
            | Op::BiDiScreenshot { context }
            | Op::BiDiPrint { context, .. } => Some(context.clone()),
            _ => None,
        };
        if let Some(context) = op_context {
            let handle = context
                .split("/frame-")
                .next()
                .unwrap_or(&context)
                .to_string();
            if let Some(window) =
                self.windows.iter().find(|w| w.handle == handle)
            {
                window.page.set_dialog_owner(&context);
            }
        } else if let Some(index) = self.current {
            if let Some(window) = self.windows.get(index) {
                if !window.frame_path.is_empty() {
                    if let Some((_, Some(context_id))) =
                        window.frame_path.last()
                    {
                        window.page.set_dialog_owner(&format!(
                            "{}/frame-{context_id}",
                            window.handle
                        ));
                    }
                }
            }
        }
        let needs_window = !matches!(
            op,
            Op::WindowHandles
                | Op::SwitchWindow(_)
                | Op::DeleteSession
                | Op::GetTimeouts
                | Op::SetTimeouts(_)
                | Op::UploadFile(_)
                | Op::GetEmulation
                | Op::GetGeolocation
                | Op::GetMedia
                | Op::GetNetworkConditions
                | Op::GetInterception
                | Op::GetInterceptLog
                | Op::ClearInterceptLog
                | Op::GetPermissions
                | Op::GetClipboard
                | Op::GetDownloads
                | Op::ClearDownloads
                | Op::WaitDownload(_)
                | Op::DownloadFileContent(_)
                | Op::AddAuthenticator(_)
                | Op::RemoveAuthenticator(_)
                | Op::ListAuthenticators
                | Op::AddCredential { .. }
                | Op::GetCredentials(_)
                | Op::RemoveCredential { .. }
                | Op::RemoveAllCredentials(_)
                | Op::SetUserVerified { .. }
                | Op::SetCredentialProperties { .. }
                | Op::LogTypes
                | Op::ContextHandles
                | Op::CurrentContext
                | Op::SwitchContext(_)
                | Op::FireSessionEvent(_)
                | Op::FedCmUnsupported(_)
                | Op::GetGpc
                | Op::SetGpc(_)
                | Op::BiDiContexts
                | Op::BiDiNavigate { .. }
                | Op::BiDiReload { .. }
                | Op::BiDiTraverse { .. }
                | Op::BiDiActivate { .. }
                | Op::BiDiCloseContext { .. }
                | Op::BiDiHandleUserPrompt { .. }
                | Op::BiDiScreenshot { .. }
                | Op::BiDiPrint { .. }
                | Op::BiDiSetViewport { .. }
                | Op::BiDiEvaluate { .. }
                | Op::BiDiAddPreload { .. }
                | Op::BiDiRemovePreload { .. }
                | Op::BiDiPoll { .. }
                | Op::BiDiEnableLog
                | Op::BiDiActions { .. }
                | Op::BiDiReleaseActions { .. }
                | Op::BiDiAddIntercept { .. }
                | Op::BiDiRemoveIntercept { .. }
                | Op::BiDiContinueRequest { .. }
                | Op::BiDiFailRequest { .. }
                | Op::BiDiProvideResponse { .. }
                | Op::BiDiContinueResponse { .. }
                | Op::BiDiContinueWithAuth { .. }
                | Op::BiDiSetCacheBehavior { .. }
                | Op::BiDiSetBypassCsp { .. }
                | Op::BiDiSetTouchOverride { .. }
                | Op::BiDiSetExtraHeaders { .. }
                | Op::BiDiAddDataCollector { .. }
                | Op::BiDiGetData { .. }
                | Op::BiDiDisownData { .. }
                | Op::BiDiRemoveDataCollector { .. }
                | Op::BiDiCreateUserContext { .. }
                | Op::BiDiRemoveUserContext { .. }
                | Op::BiDiGetUserContexts
                | Op::BiDiStorage { .. }
                | Op::BiDiEmulationOverride { .. }
                | Op::BiDiCreateContext { .. }
                | Op::SetDownloadBehavior { .. }
        );
        // CDP Target/Browser methods work with no current
        // window (round 5m: closing the last page leaves a
        // session Target.createTarget can reopen from); other
        // CDP methods get an honest error instead of reaching
        // page_mut with no window.
        if let Op::Cdp { method, .. } = &op {
            if self.current.is_none() && !self.windows.is_empty() {
                self.current = Some(0);
            }
            if self.windows.is_empty()
                && !method.starts_with("Target.")
                && !method.starts_with("Browser.")
            {
                return (
                    Ok(json!({"error": {
                        "code": -32000,
                        "message": "Target closed: no page target \
                                    in this session",
                    }})),
                    false,
                );
            }
        }
        if needs_window
            && self.current.is_none()
            && !matches!(op, Op::Cdp { .. })
        {
            return (
                Err(WdError::new(
                    404,
                    "no such window",
                    "no current window; switch to a window handle first",
                )),
                false,
            );
        }
        // Lazy JS init (see spawn): the first command that needs
        // script execution initialises the runtime on about:blank.
        // Navigation initialises it itself; url/title read plain
        // page state and must not force the bootstrap parse.
        let needs_js = needs_window
            && !matches!(op, Op::Navigate(_) | Op::GetUrl | Op::Title);
        // Round 7 task 10: first JS initialisation under a too-small
        // RLIMIT_AS makes V8 abort the whole process (SIGTRAP,
        // uncatchable by catch_unwind). Refuse explicitly instead;
        // non-JS commands and other sessions keep working.
        let current_has_js = self
            .current
            .and_then(|index| self.windows.get(index))
            .map(|window| window.page.has_js())
            .unwrap_or(false);
        let will_init_js = !current_has_js
            && (needs_js
                || matches!(
                    op,
                    Op::Navigate(_)
                        | Op::Back
                        | Op::Forward
                        | Op::Refresh
                        | Op::BiDiNavigate { .. }
                        | Op::BiDiReload { .. }
                        | Op::BiDiEvaluate { .. }
                        | Op::BiDiScreenshot { .. }
                        | Op::BiDiPrint { .. }
                                | Op::BiDiActions { .. }
                ));
        if will_init_js {
            if let Err(message) = address_space::check_js_init() {
                return (Err(WdError::new(500, "unknown error", message)), false);
            }
        }
        if needs_js {
            if let Some(index) = self.current {
                if index < self.windows.len()
                    && !self.windows[index].page.has_js()
                {
                    if let Err(e) = self.windows[index].page.ensure_js().await {
                        return (Err(WdError::from(e)), false);
                    }
                }
            }
        }
        // First script execution in a document that page hooks
        // have not reached yet (initial about:blank): install
        // the window geometry getters before user script reads
        // outerWidth/document.hidden/navigator.webdriver.
        if matches!(
            op,
            Op::ExecuteSync { .. }
                | Op::ExecuteAsync { .. }
                | Op::BiDiEvaluate { .. }
        ) {
            if let Some(index) = self.current {
                if index < self.windows.len()
                    && self.windows[index].geometry_dirty
                {
                    self.apply_geometry(index).await;
                }
            }
        }
        // pageLoadStrategy=none: the deferred load phase runs
        // before any command that observes page effects (but
        // not before url/title, which answer from commit state).
        if !matches!(op, Op::Navigate(_) | Op::GetUrl | Op::Title) {
            if let Some(index) = self.current {
                if index < self.windows.len()
                    && self.windows[index]
                        .page
                        .has_pending_document_finish()
                {
                    self.windows[index].page.settle(10_000).await;
                }
            }
        }
        if let Some(index) = self.current {
            if index < self.windows.len() {
                self.windows[index].page.sync_clipboard();
            }
        }
        let timing = std::env::var_os("RAPIDON_TIMING").is_some();
        let handle_started = std::time::Instant::now();
        // Round 5: remember where we were so navigation effects
        // (preload scripts, log hook, WebAuthn polyfill, BiDi
        // navigation events) apply to the new document.
        if let Some(index) = self.current {
            if let Some(window) = self.windows.get(index) {
                *self.shared.current_context.lock().unwrap() =
                    window.handle.clone();
            }
        }
        self.sync_shared_mirrors();
        let inject_context: Option<String> = match &op {
            Op::BiDiNavigate { context, .. }
            | Op::BiDiReload { context, .. }
            | Op::BiDiTraverse { context, .. } => Some(context.clone()),
            _ => None,
        };
        let classic_navigation = matches!(
            op,
            Op::Navigate(_) | Op::Back | Op::Forward | Op::Refresh
        );
        let inject_after = matches!(
            op,
            Op::Navigate(_)
                | Op::Back
                | Op::Forward
                | Op::Refresh
                | Op::BiDiNavigate { .. }
                | Op::BiDiReload { .. }
                | Op::BiDiTraverse { .. }
                | Op::AddAuthenticator(_)
                | Op::BiDiEnableLog
                | Op::GetLog(_)
        );
        let url_before = self
            .current
            .and_then(|index| self.windows.get_mut(index))
            .map(|window| window.page.url());
        // A3 closed-frame state: remember the selected frame so
        // a command that removes it (the engine prunes its frame
        // stack, e.g. after a click) can be told apart from a
        // navigation or an explicit frame switch.
        let frame_before = self
            .current
            .and_then(|index| self.windows.get(index))
            .map(|window| {
                (window.handle.clone(), window.page.current_frame())
            });
        if let Err(error) = self.check_frame_open(&op) {
            return (Err(error), false);
        }
        if let Err(error) = self.precheck_classic(&op) {
            return (Err(error), false);
        }
        let classic_ref_result = matches!(
            op,
            Op::Find { .. }
                | Op::ActiveElement
                | Op::ExecuteSync { .. }
                | Op::ExecuteAsync { .. }
                | Op::ShadowRoot(_)
                | Op::ElementProperty { .. }
        );
        let bidi_evaluate_context = match &op {
            Op::BiDiEvaluate { context, .. } => Some(context.clone()),
            _ => None,
        };
        let clears_frame_closed = match &op {
            Op::Navigate(_)
            | Op::Back
            | Op::Forward
            | Op::Refresh
            | Op::ParentFrame => true,
            Op::SwitchFrame(value) => {
                matches!(parse_frame_target(value), Ok(FrameTarget::Top))
            }
            _ => false,
        };
        let may_close_frame = matches!(
            op,
            Op::ElementClick(_)
                | Op::ElementSubmit(_)
                | Op::ElementValue { .. }
                | Op::ElementClear(_)
                | Op::Actions(_)
                | Op::ExecuteSync { .. }
                | Op::ExecuteAsync { .. }
                | Op::AlertAccept
                | Op::AlertDismiss
        );
        let switch_target = match &op {
            Op::SwitchFrame(value) => match parse_frame_target(value) {
                Ok(FrameTarget::Element(id)) => Some(FrameTarget::Element(
                    self.resolve_engine_id(&id),
                )),
                Ok(target) => Some(target),
                Err(_) => None,
            },
            _ => None,
        };
        let is_parent_frame = matches!(op, Op::ParentFrame);
        let is_navigation = matches!(
            op,
            Op::Navigate(_) | Op::Back | Op::Forward | Op::Refresh
        );
        self.translate_input_refs(&mut op);
        // A known shadow root whose host detached is reported
        // by the engine as stale; W3C names it detached shadow
        // root when the shadow root is the command's subject
        // (find from shadow root, or a script shadow argument).
        let detached_shadow_candidate = match &op {
            Op::Find {
                scope: FindScope::Shadow(_),
                ..
            } => true,
            Op::ExecuteSync { args, .. } | Op::ExecuteAsync { args, .. } => {
                validate_script_args(args)
                    .map(|(_, shadows)| !shadows.is_empty())
                    .unwrap_or(false)
            }
            _ => false,
        };
        let handles_before: std::collections::HashSet<String> =
            self.windows.iter().map(|w| w.handle.clone()).collect();
        let (mut result, close) = self.handle_inner(op).await;
        if classic_ref_result {
            if let Ok(value) = &mut result {
                self.translate_result_refs(value);
            }
        } else if let Ok(value) = &mut result {
            if bidi_evaluate_context.is_some() {
                self.translate_bidi_result_refs(value);
            }
            self.record_known_refs(
                value,
                bidi_evaluate_context.as_deref(),
            );
        }
        // A3 closed-frame transitions (see check_frame_open).
        if result.is_ok() {
            if let Some(index) = self.current {
                if index < self.windows.len() {
                    if is_navigation {
                        self.windows[index].frame_path.clear();
                        self.windows[index].frame_closed = false;
                        self.windows[index].frame_closed_depth = None;
                    } else if is_parent_frame {
                        self.windows[index].frame_path.pop();
                        self.windows[index].frame_closed = false;
                        self.windows[index].frame_closed_depth = None;
                    } else if let Some(target) = &switch_target {
                        match target {
                            FrameTarget::Top => {
                                self.windows[index].frame_path.clear();
                                self.windows[index].frame_closed =
                                    false;
                                self.windows[index].frame_closed_depth =
                                    None;
                            }
                            FrameTarget::Context(context_id) => {
                                // Rebuild the path as the whole
                                // ancestor chain.
                                let children = self.windows[index]
                                    .page
                                    .child_contexts();
                                let mut chain = Vec::new();
                                let mut current = *context_id;
                                loop {
                                    chain.push(current);
                                    match children.iter().find(|child| {
                                        child.context_id == current
                                    }) {
                                        Some(child)
                                            if child.parent_context_id
                                                != 0 =>
                                        {
                                            current =
                                                child.parent_context_id;
                                        }
                                        _ => break,
                                    }
                                }
                                chain.reverse();
                                self.windows[index].frame_path = chain
                                    .into_iter()
                                    .map(|context| {
                                        (
                                            FrameTarget::Context(context),
                                            Some(context),
                                        )
                                    })
                                    .collect();
                            }
                            _ => {
                                let context_id = self.windows[index]
                                    .page
                                    .current_frame_context_id();
                                self.windows[index]
                                    .frame_path
                                    .push((target.clone(), context_id));
                            }
                        }
                    } else if clears_frame_closed {
                        self.windows[index].frame_closed = false;
                        self.windows[index].frame_closed_depth = None;
                    } else if may_close_frame
                        && !self.windows[index].frame_closed
                        && !self.windows[index].frame_path.is_empty()
                    {
                        // The command may have removed the
                        // selected frame (the engine prunes its
                        // stack when it does, so stack equality
                        // cannot be the test). Same window, same
                        // top URL, and a dead step in the path
                        // means the frame was closed under us.
                        if let Some((handle, _)) = &frame_before {
                            let url_after =
                                self.windows[index].page.url();
                            if &self.windows[index].handle == handle
                                && Some(url_after) == url_before
                            {
                                if let Some(depth) =
                                    self.frame_dead_depth(index)
                                {
                                    self.windows[index].frame_closed =
                                        true;
                                    self.windows[index]
                                        .frame_closed_depth =
                                        Some(depth);
                                }
                            }
                        }
                    }
                }
            }
        }
        if detached_shadow_candidate {
            if let Err(error) = &mut result {
                if error.error == "stale element reference" {
                    *error = WdError::new(
                        404,
                        "detached shadow root",
                        error.message.clone(),
                    );
                }
            }
        }
        if timing {
            eprintln!(
                "rapidon-timing handle_inner {:.1}ms",
                handle_started.elapsed().as_secs_f64() * 1000.0
            );
        }
        self.sync_shared_mirrors();
        if close {
            return (result, true);
        }
        let ended = self.drain_queues().await;
        self.sync_shared_mirrors();
        // Window references to windows opened by the command
        // itself resolve only now that their handles exist.
        if classic_ref_result {
            if let Ok(value) = &mut result {
                self.translate_result_refs(value);
            }
        } else if let Ok(value) = &mut result {
            if bidi_evaluate_context.is_some() {
                self.translate_bidi_result_refs(value);
            }
        }
        if result.is_ok() && !ended {
            let url_after = self
                .current
                .and_then(|index| self.windows.get_mut(index))
                .map(|window| window.page.url());
            if classic_navigation {
                if let (Some(index), Some(url)) = (self.current, url_after.clone()) {
                    if let Some(window) = self.windows.get(index) {
                        let context = window.handle.clone();
                        self.record_navigation_events(&context, &url);
                        self.sync_bidi_snapshot_entry(&context);
                    }
                }
            }
            // New windows (create tab / window.open) get
            // preload scripts + hooks in their first
            // document (round 9: preload channel arguments
            // timed out because create never injected).
            let new_handles: Vec<String> = self
                .windows
                .iter()
                .map(|w| w.handle.clone())
                .filter(|h| !handles_before.contains(h))
                .collect();
            if !new_handles.is_empty() {
                self.sync_preload_scripts();
            }
            for handle in new_handles {
                if let Some(index) = self.window_index(&handle) {
                    self.inject_page_hooks_into(index).await;
                }
            }
            if inject_after || url_before != url_after {
                match &inject_context {
                    Some(context) => {
                        if let Some(index) = self.window_index(context) {
                            self.inject_page_hooks_into(index).await;
                        }
                    }
                    None => self.inject_page_hooks().await,
                }
            }
        }
        if timing {
            eprintln!(
                "rapidon-timing handle+drain {:.1}ms",
                handle_started.elapsed().as_secs_f64() * 1000.0
            );
        }
        (result, ended)
    }

    async fn handle_inner(&mut self, op: Op) -> (WdResult, bool) {
        let result: WdResult = match op {
            Op::Navigate(url) => {
                let timeout = self.timeouts.page_load_ms.map(Duration::from_millis);
                let wait = self.wait_strategy;
                self.page_mut()
                    .goto(&url, timeout, wait)
                    .await
                    .map(|_| Value::Null)
                    .map_err(WdError::from)
            }
            Op::GetUrl => Ok(json!(self.page_mut().url())),
            Op::Title => Ok(json!(self.page_mut().title())),
            Op::Source => self.page_mut().source().map(|s| json!(s)).map_err(WdError::from),
            Op::Screenshot => self
                .page_mut()
                .screenshot_png()
                .await
                .map(|png| json!(base64::engine::general_purpose::STANDARD.encode(png)))
                .map_err(WdError::from),
            Op::Find {
                using,
                value,
                scope,
                many,
            } => self.find(&using, &value, &scope, many).await,
            Op::ActiveElement => self
                .page_mut()
                .active_element()
                .map(|id| json!({ELEMENT_KEY: id}))
                .map_err(WdError::from),
            Op::ElementClick(id) => {
                // Driver prechecks the engine click does not
                // name: a disabled form control click succeeds
                // as a no-op, a file input with a selection is
                // invalid element state, and the in-view centre
                // point decides not-interactable vs intercepted.
                let script = format!(
                    "{DRIVER_ENABLED_JS}\n\
                     var el = arguments[0];\n\
                     var tag = (el.localName || '').toLowerCase();\n\
                     if (tag === 'option' || tag === 'optgroup')\n\
                       return __driver_enabled(el) ? 'click' : 'disabled';\n\
                     if (!__driver_enabled(el) &&\n\
                         ['button', 'input', 'select', 'textarea',\n\
                          'fieldset'].indexOf(tag) !== -1)\n\
                       return 'disabled';\n\
                     if (tag === 'input' &&\n\
                         (el.type || '').toLowerCase() === 'file')\n\
                       return 'file-input';\n\
                     try {{\n\
                       var ecs = getComputedStyle(el);\n\
                       if (ecs.display === 'none' ||\n\
                           ecs.visibility === 'hidden' ||\n\
                           ecs.visibility === 'collapse')\n\
                         return 'not-interactable';\n\
                     }} catch (e) {{}}\n\
                     try {{\n\
                       if (getComputedStyle(el).pointerEvents === 'none')\n\
                         return 'not-interactable';\n\
                     }} catch (e) {{}}\n\
                     function __clip() {{\n\
                       var r = el.getBoundingClientRect();\n\
                       if (r.width === 0 && r.height === 0) {{\n\
                         if (!(el.textContent || '').trim() &&\n\
                             el.children.length === 0)\n\
                           return null;\n\
                         return 'inline';\n\
                       }}\n\
                       var left = Math.max(r.left, 0);\n\
                       var top = Math.max(r.top, 0);\n\
                       var right = Math.min(r.right, window.innerWidth);\n\
                       var bottom = Math.min(r.bottom,\n\
                                             window.innerHeight);\n\
                       var anc = el.parentElement;\n\
                       while (anc) {{\n\
                         var cs = null;\n\
                         try {{ cs = getComputedStyle(anc); }}\n\
                         catch (e) {{}}\n\
                         if (cs && (cs.overflow === 'hidden' ||\n\
                                    cs.overflow === 'scroll' ||\n\
                                    cs.overflow === 'auto' ||\n\
                                    cs.overflowX === 'hidden' ||\n\
                                    cs.overflowX === 'scroll' ||\n\
                                    cs.overflowX === 'auto' ||\n\
                                    cs.overflowY === 'hidden' ||\n\
                                    cs.overflowY === 'scroll' ||\n\
                                    cs.overflowY === 'auto')) {{\n\
                           var ar = anc.getBoundingClientRect();\n\
                           left = Math.max(left, ar.left);\n\
                           top = Math.max(top, ar.top);\n\
                           right = Math.min(right, ar.right);\n\
                           bottom = Math.min(bottom, ar.bottom);\n\
                         }}\n\
                         anc = anc.parentElement;\n\
                       }}\n\
                       if (right <= left || bottom <= top) return null;\n\
                       return [Math.floor((left + right) / 2),\n\
                               Math.floor((top + bottom) / 2)];\n\
                     }}\n\
                     var __point = __clip();\n\
                     if (!__point) {{\n\
                       var __r = el.getBoundingClientRect();\n\
                       var __inView = __r.left < window.innerWidth &&\n\
                         __r.top < window.innerHeight &&\n\
                         __r.right > 0 && __r.bottom > 0;\n\
                       if (!__inView) {{\n\
                         try {{\n\
                           el.scrollIntoView({{block: 'center',\n\
                                               inline: 'center'}});\n\
                         }} catch (e) {{}}\n\
                         __point = __clip();\n\
                       }}\n\
                     }}\n\
                     if (!__point) return 'not-interactable';\n\
                     if (__point === 'inline') return 'click';\n\
                     var cx = __point[0];\n\
                     var cy = __point[1];\n\
                     var root = el.getRootNode ? el.getRootNode() : null;\n\
                     if (root && root.host) return 'click';\n\
                     var hit = document.elementFromPoint(cx, cy);\n\
                     if (hit && hit !== el && !el.contains(hit) &&\n\
                         !hit.contains(el))\n\
                       return 'intercepted';\n\
                     return 'click';"
                );
                let verdict = self
                    .element_script(&id, &script, &[])
                    .await
                    .map(|v| v.as_str().unwrap_or("click").to_string())
                    .unwrap_or_else(|_| "click".to_string());
                match verdict.as_str() {
                    "disabled" => Ok(Value::Null),
                    "file-input" => Err(WdError::new(
                        400,
                        "invalid argument",
                        "element click on a file input is not supported",
                    )),
                    "not-interactable" => Err(WdError::new(
                        400,
                        "element not interactable",
                        "element centre point is outside the viewport",
                    )),
                    "intercepted" => Err(WdError::new(
                        400,
                        "element click intercepted",
                        "element centre point is obscured by another element",
                    )),
                    _ => self
                        .page_mut()
                        .element_click(&id)
                        .await
                        .map(|_| Value::Null)
                        .map_err(WdError::from),
                }
            }
            Op::ElementValue { id, text } => {
                // Contenteditable and body/document-element
                // targets are driver-handled: the engine's
                // send-keys only accepts form controls. Plain
                // text only; special keys keep the engine path.
                let plain = !text.chars().any(|c| {
                    ('\u{e000}'..='\u{e05f}').contains(&c)
                });
                // Send keys to a frame element focuses the
                // nested browsing context and routes the keys
                // to its active document.
                let mut frame_handled = false;
                if plain
                    && self
                        .current
                        .map(|index| {
                            self.windows[index].frame_path.is_empty()
                        })
                        .unwrap_or(false)
                {
                    let is_frame = self
                        .element_script(
                            &id,
                            "var tag = (arguments[0].localName || '')\
                               .toLowerCase(); \
                             if (tag === 'iframe' || tag === 'frame') \
                               { arguments[0].focus(); return true; } \
                             return false;",
                            &[],
                        )
                        .await
                        .map(|v| v.as_bool().unwrap_or(false))
                        .unwrap_or(false);
                    if is_frame {
                        let switched = self
                            .page_mut()
                            .switch_frame(&FrameTarget::Element(
                                id.clone(),
                            ))
                            .await
                            .is_ok();
                        if switched {
                            let _ = self
                                .execute_classic_sync(
                                    "var text = arguments[0]; \
                                     var target = \
                                       document.activeElement || \
                                       document.body; \
                                     for (var i = 0; i < text.length; \
                                          i++) { \
                                       var init = {key: text[i], \
                                         bubbles: true, \
                                         cancelable: true}; \
                                       target.dispatchEvent(new \
                                         KeyboardEvent('keydown', \
                                           init)); \
                                       target.dispatchEvent(new \
                                         KeyboardEvent('keypress', \
                                           init)); \
                                       target.dispatchEvent(new \
                                         KeyboardEvent('keyup', \
                                           init)); \
                                     } \
                                     return null;",
                                    &json!([text]),
                                    Duration::from_secs(30),
                                )
                                .await;
                            let _ = self
                                .page_mut()
                                .switch_frame(&FrameTarget::Top)
                                .await;
                            if let Some(index) = self.current {
                                self.windows[index].frame_path.clear();
                                self.windows[index].frame_closed =
                                    false;
                            }
                            frame_handled = true;
                        }
                    }
                }
                let mut handled = frame_handled;
                if plain && !handled {
                    let script = format!(
                        "{DRIVER_CONTENTEDITABLE_JS}\n\
                         var el = arguments[0];\n\
                         var text = arguments[1];\n\
                         var tag = (el.localName || '').toLowerCase();\n\
                         if (__driver_content_editable(el)) {{\n\
                           var wasFocused =\n\
                             document.activeElement === el;\n\
                           var __cr = el.getBoundingClientRect();\n\
                           if (__cr.top < 0 || __cr.left < 0 ||\n\
                               __cr.bottom > window.innerHeight ||\n\
                               __cr.right > window.innerWidth) {{\n\
                             try {{\n\
                               el.scrollIntoView({{block: 'center',\n\
                                 inline: 'center'}});\n\
                             }} catch (e) {{}}\n\
                           }}\n\
                           el.focus();\n\
                           if (!wasFocused) {{\n\
                             var sel = window.getSelection();\n\
                             var range = document.createRange();\n\
                             range.selectNodeContents(el);\n\
                             range.collapse(false);\n\
                             sel.removeAllRanges();\n\
                             sel.addRange(range);\n\
                           }}\n\
                           var inserted = false;\n\
                           try {{\n\
                             inserted = document.execCommand(\n\
                               'insertText', false, text);\n\
                           }} catch (e) {{}}\n\
                           if (!inserted) {{\n\
                             var sel2 = window.getSelection();\n\
                             if (sel2.rangeCount) {{\n\
                               var r = sel2.getRangeAt(0);\n\
                               r.deleteContents();\n\
                               var node = document.createTextNode(text);\n\
                               r.insertNode(node);\n\
                               r.setStartAfter(node);\n\
                               r.collapse(true);\n\
                               sel2.removeAllRanges();\n\
                               sel2.addRange(r);\n\
                             }} else {{\n\
                               el.appendChild(\n\
                                 document.createTextNode(text));\n\
                             }}\n\
                             el.dispatchEvent(new Event('input',\n\
                               {{bubbles: true}}));\n\
                           }}\n\
                           return 'handled';\n\
                         }}\n\
                         if (tag === 'body' || tag === 'html') {{\n\
                           try {{ el.focus(); }} catch (e) {{}}\n\
                           var target = document.activeElement || el;\n\
                           for (var i = 0; i < text.length; i++) {{\n\
                             var ch = text[i];\n\
                             var init = {{key: ch, bubbles: true,\n\
                                         cancelable: true}};\n\
                             target.dispatchEvent(\n\
                               new KeyboardEvent('keydown', init));\n\
                             target.dispatchEvent(\n\
                               new KeyboardEvent('keypress', init));\n\
                             target.dispatchEvent(\n\
                               new KeyboardEvent('keyup', init));\n\
                           }}\n\
                           return 'handled';\n\
                         }}\n\
                         return 'engine';"
                    );
                    handled = self
                        .element_script(&id, &script, &[json!(text)])
                        .await
                        .map(|v| v.as_str() == Some("handled"))
                        .unwrap_or(false);
                }
                if handled {
                    Ok(Value::Null)
                } else {
                    let strict = self.strict_file_interactability;
                    self.page_mut()
                        .element_send_keys(&id, &text, strict)
                        .await
                        .map(|_| Value::Null)
                        .map_err(WdError::from)
                }
            }
            Op::ElementClear(id) => {
                // W3C element clear in the driver: editable and
                // enabled checks, scroll into view, pointer
                // interactability, focus, clear (with range/
                // color value sanitisation and file reset),
                // input/change, blur. An empty resettable
                // element fires no events.
                let script = format!(
                    "{DRIVER_ENABLED_JS}\n{DRIVER_CONTENTEDITABLE_JS}\n\
                     var el = arguments[0];\n\
                     function __err(name, message) {{\n\
                       var e = new Error(message);\n\
                       e.__driver_error_name = name;\n\
                       throw e;\n\
                     }}\n\
                     var tag = (el.localName || '').toLowerCase();\n\
                     var type = tag === 'input'\n\
                       ? (el.type || 'text').toLowerCase() : null;\n\
                     var editableTypes = ['text', 'search', 'url', 'tel',\n\
                       'email', 'password', 'date', 'month', 'week',\n\
                       'time', 'datetime-local', 'datetime', 'number', 'range',\n\
                       'color', 'file'];\n\
                     var designMode = document.designMode === 'on';\n\
                     var isEditable = tag === 'textarea' ||\n\
                       (tag === 'input' &&\n\
                        editableTypes.indexOf(type) !== -1) ||\n\
                       __driver_content_editable(el) || designMode;\n\
                     if (!isEditable)\n\
                       __err('invalid element state',\n\
                             'element is not editable');\n\
                     if (!__driver_enabled(el))\n\
                       __err('invalid element state',\n\
                             'element is disabled');\n\
                     if (el.readOnly || el.hasAttribute('readonly'))\n\
                       __err('invalid element state',\n\
                             'element is read-only');\n\
                     try {{\n\
                       el.scrollIntoView({{block: 'center',\n\
                                           inline: 'center'}});\n\
                     }} catch (e) {{\n\
                       try {{ el.scrollIntoView(); }} catch (e2) {{}}\n\
                     }}\n\
                     var r = el.getBoundingClientRect();\n\
                     if ((r.width === 0 && r.height === 0) ||\n\
                         r.right <= 0 || r.bottom <= 0 ||\n\
                         r.left >= window.innerWidth ||\n\
                         r.top >= window.innerHeight)\n\
                       __err('element not interactable',\n\
                             'element is not pointer-interactable');\n\
                     var isResettable = tag === 'textarea' ||\n\
                       (tag === 'input' && type !== 'file');\n\
                     if (isResettable && el.value === '')\n\
                       return null;\n\
                     try {{ el.focus(); }} catch (e) {{}}\n\
                     if (__driver_content_editable(el) ||\n\
                         (designMode && tag === 'body')) {{\n\
                       el.innerHTML = '';\n\
                     }} else if (type === 'file') {{\n\
                       el.value = '';\n\
                       try {{ el.files = null; }} catch (e) {{}}\n\
                     }} else {{\n\
                       if (typeof __rapidon_set_value === 'function')\n\
                         __rapidon_set_value(el, '');\n\
                       else\n\
                         el.value = '';\n\
                       if (type === 'range' && el.value === '') {{\n\
                         var min = parseFloat(el.min || '0');\n\
                         var max = parseFloat(el.max || '100');\n\
                         if (isNaN(min)) min = 0;\n\
                         if (isNaN(max)) max = 100;\n\
                         el.value = String(min + (max - min) / 2);\n\
                       }}\n\
                       if (type === 'color' && !el.value)\n\
                         el.value = '#000000';\n\
                     }}\n\
                     if (!__driver_content_editable(el) && !designMode) {{\n\
                       try {{\n\
                         el.dispatchEvent(\n\
                           new Event('input', {{bubbles: true}}));\n\
                         el.dispatchEvent(\n\
                           new Event('change', {{bubbles: true}}));\n\
                       }} catch (e) {{}}\n\
                     }}\n\
                     try {{ el.blur(); }} catch (e) {{}}\n\
                     return null;"
                );
                self.element_script(&id, &script, &[]).await
            }
            Op::ElementSubmit(id) => self
                .page_mut()
                .element_submit(&id)
                .await
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::ElementText(id) => {
                let script = format!(
                    "{DRIVER_RENDERED_TEXT_JS}\n\
                     return __driver_rendered_text(arguments[0]);"
                );
                self.element_script(&id, &script, &[]).await
            }
            Op::ElementAttribute { id, name } => {
                // W3C get element attribute: boolean attributes
                // read "true"/null by presence, everything else
                // is the attribute as written. Two Selenium
                // conveniences are kept for SDK clients: the
                // current `value`, and boolean properties that
                // are true without the attribute present.
                self.element_script(
                    &id,
                    "var el = arguments[0];\n\
                     var name = arguments[1];\n\
                     var booleanAttrs = ['allowfullscreen', 'async',\n\
                       'autofocus', 'autoplay', 'checked', 'controls',\n\
                       'default', 'defer', 'disabled', 'formnovalidate',\n\
                       'hidden', 'ismap', 'itemscope', 'loop',\n\
                       'multiple', 'muted', 'novalidate', 'open',\n\
                       'readonly', 'required', 'reversed', 'selected'];\n\
                     var lower = name.toLowerCase();\n\
                     if (booleanAttrs.indexOf(lower) !== -1) {\n\
                       if (el.hasAttribute(name)) return 'true';\n\
                       if (['checked', 'selected', 'disabled',\n\
                            'readonly', 'multiple', 'required']\n\
                             .indexOf(lower) !== -1 && el[lower])\n\
                         return 'true';\n\
                       return null;\n\
                     }\n\
                     if (lower === 'value' && 'value' in el)\n\
                       return String(el.value);\n\
                     return el.getAttribute(name);",
                    &[json!(name)],
                )
                .await
            }
            Op::ElementProperty { id, name } => {
                self.element_script(
                    &id,
                    "return arguments[0][arguments[1]];",
                    &[json!(name)],
                )
                .await
            }
            Op::ElementDisplayed(id) => self
                .page_mut()
                .element_displayed(&id)
                .map(|b| json!(b))
                .map_err(WdError::from),
            Op::ElementEnabled(id) => {
                let script = format!(
                    "{DRIVER_ENABLED_JS}\nreturn __driver_enabled(arguments[0]);"
                );
                self.element_script(&id, &script, &[]).await
            }
            Op::ElementSelected(id) => self
                .page_mut()
                .element_selected(&id)
                .map(|b| json!(b))
                .map_err(WdError::from),
            Op::ElementName(id) => {
                // Qualified name with case preserved (SVG
                // linearGradient, prefixed names); HTML
                // elements report their lowercase local name.
                self.element_script(
                    &id,
                    "var el = arguments[0];\n\
                     return (el.prefix ? el.prefix + ':' : '') +\n\
                       el.localName;",
                    &[],
                )
                .await
            }
            Op::ElementRect(id) => self.page_mut().element_rect(&id).map_err(WdError::from),
            Op::ElementCss { id, property } => self
                .page_mut()
                .element_css(&id, &property)
                .map(|v| json!(v))
                .map_err(WdError::from),
            Op::ExecuteSync { script, args } => {
                // Crash audit: enforce the W3C script timeout on sync
                // script too (null = wait forever, capped at 10 min
                // like execute/async so a runaway script cannot wedge
                // the session thread forever).
                let timeout = Duration::from_millis(self.timeouts.script_ms.unwrap_or(600_000));
                self.execute_classic_sync(&script, &args, timeout)
                    .await
            }
            Op::ExecuteAsync { script, args } => {
                // W3C null script timeout means "wait forever"; cap at
                // 10 minutes so a lost callback cannot wedge a session
                // thread forever (declared limit).
                let timeout = Duration::from_millis(self.timeouts.script_ms.unwrap_or(600_000));
                self.execute_classic_async(&script, &args, timeout)
                    .await
            }
            Op::GetCookies => Ok(Value::Array(
                self.page_mut().cookies().iter().map(cookie_to_json).collect(),
            )),
            Op::GetCookie(name) => match self
                .page_mut()
                .cookies()
                .iter()
                .find(|c| c.name == name)
                .map(cookie_to_json)
            {
                Some(cookie) => Ok(cookie),
                None => Err(WdError::new(
                    404,
                    "no such cookie",
                    format!("no cookie named {name:?} for the current page"),
                )),
            },
            Op::AddCookie(value) => self.add_cookie(&value),
            Op::DeleteCookie(name) => {
                self.page_mut().delete_cookie(&name);
                Ok(Value::Null)
            }
            Op::DeleteAllCookies => {
                self.page_mut().delete_all_cookies();
                Ok(Value::Null)
            }
            Op::GetTimeouts => Ok(self.timeouts.to_json()),
            Op::SetTimeouts(value) => self.timeouts.apply(&value, false).map(|_| Value::Null),
            Op::WindowHandle => Ok(json!(
                self.windows[self.current.expect("checked")].handle
            )),
            Op::WindowHandles => Ok(json!(self
                .windows
                .iter()
                .map(|w| w.handle.clone())
                .collect::<Vec<_>>())),
            Op::GetWindowRect => Ok(self.window_rect()),
            Op::WindowMaximize => {
                self.set_window_state(WindowState::Maximized).await
            }
            Op::WindowMinimize => {
                self.set_window_state(WindowState::Minimized).await
            }
            Op::WindowFullscreen => {
                self.set_window_state(WindowState::Fullscreen).await
            }
            Op::Fingerprint => self
                .page_mut()
                .fingerprint_json()
                .await
                .map_err(WdError::from),
            Op::Cdp { method, params } => {
                Ok(cdp::dispatch(self, &method, &params).await)
            }
            Op::SetWindowRect(value) => self.set_window_rect(&value).await,
            Op::SwitchWindow(handle) => {
                match self.windows.iter().position(|w| w.handle == handle) {
                    Some(index) => {
                        self.current = Some(index);
                        // Switch to window sets the current
                        // browsing context to that window's
                        // top-level context.
                        let _ = self.windows[index]
                            .page
                            .switch_frame(&FrameTarget::Top)
                            .await;
                        self.windows[index].frame_path.clear();
                        self.windows[index].frame_closed = false;
                        Ok(Value::Null)
                    }
                    None => Err(WdError::new(
                        404,
                        "no such window",
                        format!("no window with handle {handle:?}"),
                    )),
                }
            }
            Op::NewWindow(kind) => {
                if kind != "tab" && kind != "window" {
                    Err(WdError::invalid_argument(format!(
                        "new window type must be \"tab\" or \"window\", got {kind:?}"
                    )))
                } else {
                    match self.open_window("about:blank").await {
                        Ok(handle) => {
                            // W3C: the new window becomes current only
                            // after an explicit switch; keep current.
                            Ok(json!({"handle": handle, "type": kind}))
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            Op::CloseWindow => {
                let index = self.current.expect("checked");
                // Closing runs beforeunload: classic sessions
                // auto-accept it; a BiDi "ignore" handler leaves
                // the prompt open (this command blocks until it
                // is handled) and dismissing cancels the close.
                if !self.windows[index].page.run_beforeunload() {
                    return (Err(WdError::new(
                        500,
                        "unknown error",
                        "window close canceled by beforeunload prompt",
                    )), false);
                }
                self.windows[index].page.fire_pagehide();
                self.windows.remove(index);
                self.current = None;
                let handles: Vec<String> =
                    self.windows.iter().map(|w| w.handle.clone()).collect();
                if handles.is_empty() {
                    return (Ok(json!(handles)), true);
                }
                Ok(json!(handles))
            }
            Op::Back => self.page_mut().back().await.map(|_| Value::Null).map_err(WdError::from),
            Op::Forward => self
                .page_mut()
                .forward()
                .await
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::Refresh => self
                .page_mut()
                .refresh()
                .await
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::AlertText => self
                .page_mut()
                .alert_text()
                .map(|t| json!(t))
                .map_err(WdError::from),
            Op::BiDiHandleUserPrompt { .. } => Err(WdError::new(
                404,
                "no such alert",
                "no alert is open",
            )),
            Op::AlertAccept => self
                .page_mut()
                .alert_accept()
                .await
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::AlertDismiss => self
                .page_mut()
                .alert_dismiss()
                .await
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::AlertSendText(text) => self
                .page_mut()
                .alert_send_text(&text)
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::SwitchFrame(value) => {
                let target = parse_frame_target(&value);
                match target {
                    Ok(target) => self
                        .page_mut()
                        .switch_frame(&target)
                        .await
                        .map(|_| Value::Null)
                        .map_err(WdError::from),
                    Err(e) => Err(e),
                }
            }
            Op::ParentFrame => {
                let Some(index) = self.current else {
                    return (Ok(Value::Null), false);
                };
                if self.windows[index].frame_closed {
                    let path = self.windows[index].frame_path.clone();
                    let depth = self.windows[index]
                        .frame_closed_depth
                        .unwrap_or(path.len().saturating_sub(1));
                    if depth + 1 < path.len() {
                        // An ancestor was removed: the parent
                        // browsing context is gone too.
                        Err(WdError::new(
                            404,
                            "no such window",
                            "the parent frame was removed from \
                             the document",
                        ))
                    } else {
                        // Only the selected frame was removed:
                        // land on its parent.
                        let chain: Vec<u32> = path[..depth]
                            .iter()
                            .filter_map(|(_, context)| *context)
                            .collect();
                        self.windows[index]
                            .page
                            .restore_frame_contexts(&chain)
                            .map(|_| Value::Null)
                            .map_err(|_| {
                                WdError::new(
                                    404,
                                    "no such window",
                                    "the parent frame was removed \
                                     from the document",
                                )
                            })
                    }
                } else {
                    self.page_mut().parent_frame();
                    Ok(Value::Null)
                }
            }
            Op::Actions(payload) => self
                .page_mut()
                .perform_actions(&payload)
                .await
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::ReleaseActions => self
                .page_mut()
                .release_actions()
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::Print(value) => match parse_print_options(&value) {
                Ok(options) => self
                    .page_mut()
                    .print_pdf(&options)
                    .await
                    .map(|pdf| {
                        json!(base64::engine::general_purpose::STANDARD.encode(pdf))
                    })
                    .map_err(WdError::from),
                Err(e) => Err(e),
            },
            Op::ElementScreenshot(id) => self
                .page_mut()
                .element_screenshot_png(&id)
                .await
                .map(|png| {
                    json!(base64::engine::general_purpose::STANDARD.encode(png))
                })
                .map_err(WdError::from),
            Op::ShadowRoot(id) => self
                .page_mut()
                .shadow_root(&id)
                .map(|shadow| json!({SHADOW_KEY: shadow}))
                .map_err(WdError::from),
            Op::UploadFile(value) => self.upload_file(&value),
            Op::CaptureRequests => self
                .require_capture()
                .map(|_| self.page_mut().capture().requests_json()),
            Op::CaptureResponses => self
                .require_capture()
                .map(|_| self.page_mut().capture().responses_json()),
            Op::CaptureHar => self
                .require_capture()
                .map(|_| self.page_mut().capture().har_json()),
            Op::CaptureClear => self.require_capture().map(|_| {
                self.page_mut().capture().clear();
                Value::Null
            }),
            Op::GetEmulation => Ok(self
                .browser
                .emulation()
                .lock()
                .unwrap()
                .to_json()),
            Op::SetLocale(value) => {
                let locale = match value.get("locale") {
                    Some(Value::Null) | None => None,
                    Some(Value::String(s)) if s.is_empty() => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    _ => {
                        return (
                            Err(WdError::invalid_argument(
                                "locale must be a string or null",
                            )),
                            false,
                        )
                    }
                };
                let result = self
                    .page_mut()
                    .set_locale(locale)
                    .await
                    .map_err(WdError::from);
                if result.is_ok() {
                    self.apply_emulation_all();
                }
                result.map(|_| {
                    self.browser.emulation().lock().unwrap().to_json()
                })
            }
            Op::SetTimezone(value) => {
                let timezone = match value.get("timezone") {
                    Some(Value::Null) | None => None,
                    Some(Value::String(s)) if s.is_empty() => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    _ => {
                        return (
                            Err(WdError::invalid_argument(
                                "timezone must be a string or null",
                            )),
                            false,
                        )
                    }
                };
                let result = self
                    .page_mut()
                    .set_timezone(timezone)
                    .map_err(WdError::from);
                if result.is_ok() {
                    self.apply_emulation_all();
                }
                result.map(|_| {
                    self.browser.emulation().lock().unwrap().to_json()
                })
            }
            Op::GetGeolocation => {
                let state = self.browser.emulation().lock().unwrap();
                Ok(match state.geolocation {
                    Some(geo) => json!({
                        "latitude": geo.latitude,
                        "longitude": geo.longitude,
                        "accuracy": geo.accuracy,
                        "altitude": geo.altitude,
                    }),
                    None => Value::Null,
                })
            }
            Op::SetGeolocation(value) => {
                // rapidon shape {latitude,longitude,accuracy?} and
                // legacy JSONWP {location:{latitude,longitude,altitude?}}.
                let source = value.get("location").unwrap_or(&value);
                let latitude = source.get("latitude").and_then(|v| v.as_f64());
                let longitude = source.get("longitude").and_then(|v| v.as_f64());
                match (latitude, longitude) {
                    (Some(latitude), Some(longitude)) => {
                        let geo = Geolocation {
                            latitude,
                            longitude,
                            accuracy: source
                                .get("accuracy")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(10.0),
                            altitude: source
                                .get("altitude")
                                .and_then(|v| v.as_f64()),
                        };
                        let result = self
                            .page_mut()
                            .set_geolocation(Some(geo))
                            .map_err(WdError::from);
                        if result.is_ok() {
                            self.apply_emulation_all();
                        }
                        result.map(|_| {
                            json!({
                                "latitude": latitude,
                                "longitude": longitude,
                                "accuracy": geo.accuracy,
                                "altitude": geo.altitude,
                            })
                        })
                    }
                    _ => Err(WdError::invalid_argument(
                        "geolocation requires numeric latitude and longitude",
                    )),
                }
            }
            Op::ClearGeolocation => {
                let result = self
                    .page_mut()
                    .set_geolocation(None)
                    .map_err(WdError::from);
                if result.is_ok() {
                    self.apply_emulation_all();
                }
                result.map(|_| Value::Null)
            }
            Op::GetMedia => {
                let state = self.browser.emulation().lock().unwrap();
                Ok(json!({
                    "colorScheme": if state.dark_color_scheme { "dark" } else { "light" },
                    "reducedMotion": if state.reduced_motion { "reduce" } else { "no-preference" },
                }))
            }
            Op::SetMedia(value) => {
                let current = {
                    let state = self.browser.emulation().lock().unwrap();
                    (state.dark_color_scheme, state.reduced_motion)
                };
                let mut dark = current.0;
                let mut reduced = current.1;
                if let Some(scheme) =
                    value.get("colorScheme").and_then(|v| v.as_str())
                {
                    match scheme {
                        "dark" => dark = true,
                        "light" | "no-preference" => dark = false,
                        other => {
                            return (
                                Err(WdError::invalid_argument(format!(
                                    "colorScheme {other:?} must be dark, light, or no-preference"
                                ))),
                                false,
                            )
                        }
                    }
                }
                if let Some(motion) =
                    value.get("reducedMotion").and_then(|v| v.as_str())
                {
                    match motion {
                        "reduce" => reduced = true,
                        "no-preference" => reduced = false,
                        other => {
                            return (
                                Err(WdError::invalid_argument(format!(
                                    "reducedMotion {other:?} must be reduce or no-preference"
                                ))),
                                false,
                            )
                        }
                    }
                }
                // Feature-list shape (CDP setEmulatedMedia style).
                if let Some(features) = value.get("features").and_then(|v| v.as_array()) {
                    for feature in features {
                        let name = feature.get("name").and_then(|v| v.as_str());
                        let feature_value =
                            feature.get("value").and_then(|v| v.as_str()).unwrap_or("");
                        match name {
                            Some("prefers-color-scheme") => {
                                dark = feature_value == "dark";
                            }
                            Some("prefers-reduced-motion") => {
                                reduced = feature_value == "reduce";
                            }
                            Some(other) => {
                                return (
                                    Err(WdError::unsupported(format!(
                                        "media feature {other:?} is not emulated by the engine \
                                         (prefers-color-scheme and prefers-reduced-motion only)"
                                    ))),
                                    false,
                                )
                            }
                            None => {
                                return (
                                    Err(WdError::invalid_argument(
                                        "media feature requires a string name",
                                    )),
                                    false,
                                )
                            }
                        }
                    }
                }
                self.page_mut().set_media_preferences(dark, reduced);
                self.apply_emulation_all();
                Ok(json!({
                    "colorScheme": if dark { "dark" } else { "light" },
                    "reducedMotion": if reduced { "reduce" } else { "no-preference" },
                }))
            }
            Op::GetNetworkConditions => {
                let state = self.browser.intercept().lock().unwrap();
                Ok(json!({
                    "offline": state.offline,
                    "latencyMs": state.latency_ms,
                }))
            }
            Op::SetNetworkConditions(value) => {
                for key in ["downloadThroughput", "uploadThroughput",
                            "downloadThroughputBps", "uploadThroughputBps"] {
                    if let Some(n) = value.get(key).and_then(|v| v.as_f64()) {
                        if n > 0.0 {
                            return (
                                Err(WdError::unsupported(
                                    "bandwidth throttling is not available: the engine \
                                     interception channel resolves requests before the \
                                     response streams, so there is no point at which \
                                     RAPIDON can pace response bytes; offline and \
                                     latencyMs are supported",
                                )),
                                false,
                            );
                        }
                    }
                }
                let offline = value
                    .get("offline")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let latency_ms = value
                    .get("latencyMs")
                    .or_else(|| value.get("latency"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                {
                    let mut state = self.browser.intercept().lock().unwrap();
                    state.offline = offline;
                    state.latency_ms = latency_ms;
                }
                self.browser.emulation().lock().unwrap().offline = offline;
                self.sync_interception_engine();
                self.apply_emulation_all();
                Ok(json!({"offline": offline, "latencyMs": latency_ms}))
            }
            Op::GetInterception => {
                let state = self.browser.intercept().lock().unwrap();
                Ok(json!({
                    "enabled": state.enabled,
                    "rules": state.rules.iter().map(|r| r.to_json()).collect::<Vec<_>>(),
                    "requestBodyKnown": false,
                }))
            }
            Op::SetInterception(value) => {
                if let Some(rules) = value.get("rules").and_then(|v| v.as_array()) {
                    let mut parsed = Vec::new();
                    for rule in rules {
                        match parse_intercept_rule(rule) {
                            Ok(rule) => parsed.push(rule),
                            Err(e) => return (Err(e), false),
                        }
                    }
                    let mut state = self.browser.intercept().lock().unwrap();
                    state.rules.clear();
                    for rule in parsed {
                        state.add_rule(rule);
                    }
                }
                if let Some(enabled) = value.get("enabled").and_then(|v| v.as_bool()) {
                    self.browser.intercept().lock().unwrap().enabled = enabled;
                }
                self.sync_interception_engine();
                let state = self.browser.intercept().lock().unwrap();
                Ok(json!({
                    "enabled": state.enabled,
                    "rules": state.rules.iter().map(|r| r.to_json()).collect::<Vec<_>>(),
                    "requestBodyKnown": false,
                }))
            }
            Op::AddInterceptRule(value) => match parse_intercept_rule(&value) {
                Ok(rule) => {
                    let id = self.browser.intercept().lock().unwrap().add_rule(rule);
                    self.sync_interception_engine();
                    Ok(json!({"id": id}))
                }
                Err(e) => Err(e),
            },
            Op::DeleteInterceptRule(id) => {
                let removed = {
                    let mut state = self.browser.intercept().lock().unwrap();
                    let before = state.rules.len();
                    state.rules.retain(|r| r.id != id);
                    if state.rules.is_empty() {
                        state.enabled = false;
                    }
                    before != state.rules.len()
                };
                self.sync_interception_engine();
                if removed {
                    for window in &mut self.windows {
                        window.page.wire_interception();
                    }
                    Ok(Value::Null)
                } else {
                    Err(WdError::new(
                        404,
                        "no such interception rule",
                        format!("no interception rule with id {id:?}"),
                    ))
                }
            }
            Op::ClearInterceptRules => {
                {
                    let mut state = self.browser.intercept().lock().unwrap();
                    state.rules.clear();
                    state.enabled = false;
                }
                self.sync_interception_engine();
                Ok(Value::Null)
            }
            Op::GetInterceptLog => Ok(Value::Array(
                self.browser.intercept().lock().unwrap().log.clone(),
            )),
            Op::ClearInterceptLog => {
                self.browser.intercept().lock().unwrap().log.clear();
                Ok(Value::Null)
            }
            Op::GetPermissions => Ok(json!(
                self.browser.emulation().lock().unwrap().permissions
            )),
            Op::SetPermission(value) => {
                // W3C Permissions shape {descriptor:{name}, state}
                // and rapidon shape {name, state}.
                let name = value
                    .get("descriptor")
                    .and_then(|d| d.get("name"))
                    .or_else(|| value.get("name"))
                    .and_then(|v| v.as_str());
                let state = value.get("state").and_then(|v| v.as_str());
                // Round 100% (C1): BiDi origin/userContext scope.
                let origin =
                    value.get("origin").and_then(|v| v.as_str());
                let user_context =
                    value.get("userContext").and_then(|v| v.as_str());
                match (name, state) {
                    (Some(name), Some(state)) => {
                        let result = match origin {
                            Some(origin) => self
                                .page_mut()
                                .set_permission_origin(
                                    name,
                                    state,
                                    origin,
                                    user_context,
                                )
                                .map_err(WdError::from),
                            None => self
                                .page_mut()
                                .set_permission(name, state)
                                .map_err(WdError::from),
                        };
                        if result.is_ok() {
                            self.apply_emulation_all();
                        }
                        result.map(|_| Value::Null)
                    }
                    _ => Err(WdError::invalid_argument(
                        "permission requires {descriptor:{name}, state} or {name, state}",
                    )),
                }
            }
            Op::ClearPermissions => {
                self.page_mut().clear_permissions();
                self.apply_emulation_all();
                Ok(Value::Null)
            }
            Op::GetClipboard => Ok(json!({
                "text": self.browser.emulation().lock().unwrap().clipboard_text,
            })),
            Op::SetClipboard(value) => {
                let text = value
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        WdError::invalid_argument("clipboard requires \"text\" string")
                    });
                match text {
                    Ok(text) => {
                        self.page_mut().set_clipboard_text(text.to_string());
                        self.apply_emulation_all();
                        Ok(Value::Null)
                    }
                    Err(e) => Err(e),
                }
            }
            Op::StorageAll(kind) => {
                self.page_mut().storage_all(&kind).map_err(WdError::from)
            }
            Op::StorageGet { kind, key } => self
                .page_mut()
                .storage_get(&kind, &key)
                .map_err(WdError::from),
            Op::StorageSet { kind, body } => {
                let key = body.get("key").and_then(|v| v.as_str());
                let value = body.get("value").and_then(|v| v.as_str());
                match (key, value) {
                    (Some(key), Some(value)) => self
                        .page_mut()
                        .storage_set(&kind, key, value)
                        .map(|_| Value::Null)
                        .map_err(WdError::from),
                    _ => Err(WdError::invalid_argument(
                        "storage set requires string \"key\" and \"value\"",
                    )),
                }
            }
            Op::StorageRemove { kind, key } => self
                .page_mut()
                .storage_remove(&kind, &key)
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::StorageClear(kind) => self
                .page_mut()
                .storage_clear(&kind)
                .map(|_| Value::Null)
                .map_err(WdError::from),
            Op::GetDownloads => Ok(json!({
                "directory": self.download_dir.to_string_lossy(),
                "downloads": self.downloads.iter().map(|d| d.to_json()).collect::<Vec<_>>(),
                "names": self.downloads.iter()
                    .filter(|d| d.state == "complete")
                    .map(|d| d.filename.clone())
                    .collect::<Vec<_>>(),
            })),
            Op::ClearDownloads => {
                for record in self.downloads.drain(..) {
                    if !record.path.is_empty() {
                        let _ = std::fs::remove_file(&record.path);
                    }
                }
                Ok(Value::Null)
            }
            Op::WaitDownload(value) => {
                // Downloads complete synchronously during the command
                // that triggered them (drain after each command), so
                // waiting is a bounded poll of the record list in
                // case a disposition scan lands late.
                let filename = value
                    .get("filename")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let timeout_ms = value
                    .get("timeoutMs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5_000)
                    .min(60_000);
                let deadline =
                    std::time::Instant::now() + Duration::from_millis(timeout_ms);
                loop {
                    self.scan_disposition_downloads();
                    let found = self.downloads.iter().rev().find(|d| {
                        filename
                            .as_deref()
                            .map(|name| d.filename == name)
                            .unwrap_or(true)
                    });
                    if let Some(record) = found {
                        if record.state == "complete" {
                            return (Ok(record.to_json()), false);
                        }
                        if record.state == "failed" {
                            return (
                                Err(WdError::new(
                                    500,
                                    "unknown error",
                                    format!(
                                        "download {} failed: {}",
                                        record.filename,
                                        record.error.clone().unwrap_or_default()
                                    ),
                                )),
                                false,
                            );
                        }
                    }
                    if std::time::Instant::now() >= deadline {
                        return (
                            Err(WdError::new(
                                500,
                                "timeout",
                                format!(
                                    "no completed download{} within {timeout_ms}ms",
                                    filename
                                        .map(|n| format!(" named {n:?}"))
                                        .unwrap_or_default()
                                ),
                            )),
                            false,
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Op::DownloadFileContent(value) => {
                let name = value
                    .get("name")
                    .or_else(|| value.get("filename"))
                    .and_then(|v| v.as_str());
                match name {
                    Some(name) => {
                        let record = self
                            .downloads
                            .iter()
                            .rev()
                            .find(|d| d.filename == name && d.state == "complete");
                        match record {
                            Some(record) => match std::fs::read(&record.path) {
                                Ok(bytes) => Ok(json!({
                                    "filename": record.filename,
                                    "contents": base64::engine::general_purpose::STANDARD
                                        .encode(&bytes),
                                })),
                                Err(e) => Err(WdError::new(
                                    500,
                                    "unknown error",
                                    format!("cannot read download {name:?}: {e}"),
                                )),
                            },
                            None => Err(WdError::new(
                                404,
                                "no such download",
                                format!("no completed download named {name:?}"),
                            )),
                        }
                    }
                    None => Err(WdError::invalid_argument(
                        "download file requires \"name\"",
                    )),
                }
            }
            Op::AddAuthenticator(body) => {
                self.next_authenticator += 1;
                let id = format!("authenticator-{}", self.next_authenticator);
                match webauthn::parse_authenticator(id.clone(), &body) {
                    Ok(authenticator) => {
                        self.authenticators.lock().unwrap().push(authenticator);
                        Ok(json!(id))
                    }
                    Err(e) => Err(e),
                }
            }
            Op::RemoveAuthenticator(id) => {
                let mut store = self.authenticators.lock().unwrap();
                let before = store.len();
                store.retain(|auth| auth.id != id);
                if store.len() != before {
                    Ok(Value::Null)
                } else {
                    Err(WdError::invalid_argument(format!(
                        "no virtual authenticator with id {id:?}"
                    )))
                }
            }
            Op::ListAuthenticators => Ok(Value::Array(
                self.authenticators
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|auth| auth.options_json())
                    .collect(),
            )),
            Op::AddCredential { authenticator_id, body } => {
                match webauthn::parse_credential(&body) {
                    Ok(credential) => self
                        .with_authenticator(&authenticator_id, |authenticator| {
                            authenticator
                                .credentials
                                .retain(|c| c.credential_id != credential.credential_id);
                            authenticator.credentials.push(credential);
                        })
                        .map(|_| Value::Null),
                    Err(e) => Err(e),
                }
            }
            Op::GetCredentials(id) => {
                let properties = self.credential_properties.clone();
                self.with_authenticator(&id, |authenticator| {
                    Value::Array(
                        authenticator
                            .credentials
                            .iter()
                            .map(|c| {
                                let mut json = c.to_json();
                                let key = (
                                    id.clone(),
                                    webauthn::b64url(&c.credential_id),
                                );
                                if let Some(props) = properties.get(&key) {
                                    if let (Some(dst), Some(src)) =
                                        (json.as_object_mut(), props.as_object())
                                    {
                                        for (k, v) in src {
                                            dst.insert(k.clone(), v.clone());
                                        }
                                    }
                                }
                                json
                            })
                            .collect(),
                    )
                })
            }
            Op::RemoveCredential { authenticator_id, credential_id } => {
                match webauthn::b64_decode(&credential_id) {
                    Ok(bytes) => match self.with_authenticator(
                        &authenticator_id,
                        |authenticator| {
                            let before = authenticator.credentials.len();
                            authenticator
                                .credentials
                                .retain(|c| c.credential_id != bytes);
                            authenticator.credentials.len() != before
                        },
                    ) {
                        Ok(true) => Ok(Value::Null),
                        Ok(false) => Err(WdError::invalid_argument(format!(
                            "no credential with id {credential_id:?}"
                        ))),
                        Err(e) => Err(e),
                    },
                    Err(e) => Err(e),
                }
            }
            Op::RemoveAllCredentials(id) => self
                .with_authenticator(&id, |authenticator| {
                    authenticator.credentials.clear();
                })
                .map(|_| Value::Null),
            Op::SetUserVerified { authenticator_id, verified } => self
                .with_authenticator(&authenticator_id, |authenticator| {
                    authenticator.is_user_verified = verified;
                })
                .map(|_| Value::Null),
            Op::SetCredentialProperties {
                authenticator_id,
                credential_id,
                body,
            } => {
                // Strict property shapes first (invalid
                // argument), then authenticator/credential
                // existence (also invalid argument per WPT).
                let Some(props) = body.as_object() else {
                    return (
                        Err(invalid(
                            "credential properties parameters must be an object",
                        )),
                        false,
                    );
                };
                for field in ["backupEligibility", "backupState"] {
                    if let Some(value) = props.get(field) {
                        if !value.is_boolean() {
                            return (
                                Err(invalid(format!(
                                    "credential property {field} must be a boolean"
                                ))),
                                false,
                            );
                        }
                    }
                }
                if let Some(sign_count) = props.get("signCount") {
                    if !sign_count.is_null() {
                        match json_integer(sign_count) {
                            Some(n) if (0..=4_294_967_295).contains(&n) => {}
                            _ => {
                                return (
                                    Err(invalid(
                                        "credential property signCount must be null \
                                         or an integer in [0, 4294967295]",
                                    )),
                                    false,
                                )
                            }
                        }
                    }
                }
                let bytes = match webauthn::b64_decode(&credential_id) {
                    Ok(bytes) => bytes,
                    Err(e) => return (Err(e), false),
                };
                let canonical = webauthn::b64url(&bytes);
                let sign_count = props
                    .get("signCount")
                    .and_then(|v| json_integer(v))
                    .map(|n| n as u64);
                let found = self.with_authenticator(
                    &authenticator_id,
                    |authenticator| {
                        match authenticator
                            .credentials
                            .iter_mut()
                            .find(|c| c.credential_id == bytes)
                        {
                            Some(credential) => {
                                if props.contains_key("signCount") {
                                    // Null clears the counter.
                                    credential.sign_count = sign_count;
                                }
                                true
                            }
                            None => false,
                        }
                    },
                );
                match found {
                    Ok(true) => {
                        let entry = self
                            .credential_properties
                            .entry((authenticator_id, canonical))
                            .or_insert_with(|| json!({}));
                        if let Some(dst) = entry.as_object_mut() {
                            for (k, v) in props {
                                dst.insert(k.clone(), v.clone());
                            }
                        }
                        Ok(Value::Null)
                    }
                    Ok(false) => Err(invalid(format!(
                        "no credential with id {credential_id:?}"
                    ))),
                    Err(e) => Err(e),
                }
            }
            Op::LogTypes => Ok(json!(["browser"])),
            Op::GetLog(kind) => {
                if kind != "browser" {
                    Err(WdError::invalid_argument(format!(
                        "log type {kind:?} is not available; available: [\"browser\"]"
                    )))
                } else {
                    // Enable capture for subsequent documents; the
                    // hook is injected into the current document by
                    // handle() after this command, and entries are
                    // drained from the page on each poll/command.
                    self.log_hook_enabled = true;
                    self.drain_browser_log().await;
                    let entries = std::mem::take(&mut self.browser_log);
                    Ok(Value::Array(entries))
                }
            }
            Op::ComputedLabel(id) => {
                self.page_mut()
                    .execute_sync(COMPUTED_LABEL_JS, &json!([{ELEMENT_KEY: id}]))
                    .await
                    .map_err(WdError::from)
            }
            Op::ComputedRole(id) => {
                self.page_mut()
                    .execute_sync(COMPUTED_ROLE_JS, &json!([{ELEMENT_KEY: id}]))
                    .await
                    .map_err(WdError::from)
            }
            Op::GetNetworkConnection => {
                let offline = self.browser.intercept().lock().unwrap().offline;
                // Selenium bitmask: 1 = airplane mode, 6 = wifi+data.
                Ok(json!(if offline { 1 } else { 6 }))
            }
            Op::SetNetworkConnection(value) => {
                let raw = value
                    .get("parameters")
                    .and_then(|p| p.get("type"))
                    .or_else(|| value.get("type"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let offline = match &raw {
                    Value::Number(n) => {
                        let bits = n.as_i64().unwrap_or(6);
                        bits == 0 || bits & 1 != 0
                    }
                    Value::String(s) => match s.to_lowercase().as_str() {
                        "none" | "airplane" | "offline" => true,
                        "wifi" | "data" | "all" | "online" => false,
                        other => {
                            return (
                                Err(WdError::invalid_argument(format!(
                                    "network connection type {other:?} not supported"
                                ))),
                                false,
                            )
                        }
                    },
                    _ => {
                        return (
                            Err(WdError::invalid_argument(
                                "network_connection requires parameters.type",
                            )),
                            false,
                        )
                    }
                };
                {
                    let mut state = self.browser.intercept().lock().unwrap();
                    state.offline = offline;
                }
                self.browser.emulation().lock().unwrap().offline = offline;
                self.sync_interception_engine();
                self.apply_emulation_all();
                Ok(json!(if offline { 1 } else { 6 }))
            }
            Op::GetOrientation => {
                let (width, height) = self.page_mut().viewport();
                Ok(json!(if height >= width {
                    "portrait-primary"
                } else {
                    "landscape-primary"
                }))
            }
            Op::SetOrientation(value) => {
                let orientation = value
                    .get("orientation")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                let (width, height) = self.page_mut().viewport();
                let (long, short) = if width >= height {
                    (width, height)
                } else {
                    (height, width)
                };
                match orientation.as_str() {
                    "portrait" | "portrait-primary" | "portrait-secondary" => {
                        self.page_mut().set_viewport(short, long);
                        Ok(json!("portrait-primary"))
                    }
                    "landscape" | "landscape-primary" | "landscape-secondary" => {
                        self.page_mut().set_viewport(long, short);
                        Ok(json!("landscape-primary"))
                    }
                    other => Err(WdError::invalid_argument(format!(
                        "orientation {other:?} must be portrait/landscape \
                         (optionally -primary/-secondary)"
                    ))),
                }
            }
            Op::ContextHandles => Ok(json!(self
                .windows
                .iter()
                .map(|w| w.handle.clone())
                .collect::<Vec<_>>())),
            Op::CurrentContext => match self.current {
                Some(index) => Ok(json!(self.windows[index].handle)),
                None => Err(WdError::new(
                    404,
                    "no such window",
                    "no current context; switch to a context first",
                )),
            },
            Op::SwitchContext(handle) => {
                match self.windows.iter().position(|w| w.handle == handle) {
                    Some(index) => {
                        self.current = Some(index);
                        Ok(Value::Null)
                    }
                    None => Err(WdError::new(
                        404,
                        "no such window",
                        format!("no context with handle {handle:?}"),
                    )),
                }
            }
            Op::FireSessionEvent(body) => {
                let event_type = body
                    .get("eventType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if event_type.is_empty() {
                    Err(WdError::invalid_argument(
                        "se/event requires \"eventType\"",
                    ))
                } else {
                    self.session_events.push(json!({
                        "eventType": event_type,
                        "payload": body.get("payload").cloned().unwrap_or(json!({})),
                        "atUnixMs": now_unix_ms(),
                    }));
                    Ok(Value::Null)
                }
            }
            Op::GetGpc => Ok(json!({"gpc": self.gpc})),
            Op::SetGpc(value) => {
                self.gpc = value;
                // Push the Sec-GPC signal (or its removal) to
                // every window through the extra-headers merge.
                for index in 0..self.windows.len() {
                    self.apply_overrides_to(index).await;
                }
                Ok(json!({"gpc": self.gpc}))
            }
            Op::FedCmUnsupported(command) => Err(WdError::unsupported(format!(
                "FedCM ({command}) is not supported: the engine has no \
                 FedCM/IdentityCredential implementation, and RAPIDON \
                 does not fake identity-provider dialogs"
            ))),
            Op::BiDiWorkerRealms => {
                Ok(Value::Array(self.bidi_worker_realms.clone()))
            }
            Op::BiDiContexts => {
                let current = self.current;
                let mut contexts = Vec::new();
                for (index, window) in self.windows.iter_mut().enumerate() {
                    let (width, height) = window.page.viewport();
                    contexts.push(json!({
                        "context": window.handle,
                        "parent": Value::Null,
                        "clientWindow": window.handle,
                        "userContext": window.user_context,
                        "origin": origin_of(&window.page.url()),
                        "url": window.page.url(),
                        "name": window.name,
                        "current": Some(index) == current,
                        "width": width,
                        "height": height,
                        "hasPlannedNavigation": false,
                        "originalOpener": window.opener,
                    }));
                    for child in window.page.child_contexts() {
                        let parent = if child.parent_context_id == 0 {
                            window.handle.clone()
                        } else {
                            child_context_id(
                                &window.handle,
                                child.parent_context_id,
                            )
                        };
                        let child_origin = {
                            let own = origin_of(&child.url);
                            if child.url.contains("://") {
                                own
                            } else {
                                origin_of(&window.page.url())
                            }
                        };
                        contexts.push(json!({
                            "context": child_context_id(
                                &window.handle,
                                child.context_id,
                            ),
                            "parent": parent,
                            "clientWindow": window.handle,
                            "userContext": window.user_context,
                            "origin": child_origin,
                            "url": child.url,
                            "name": child.name,
                            "current": false,
                            "width": width,
                            "height": height,
                            "hasPlannedNavigation":
                                child.planned_navigation,
                            "hasRealm": child.frame_id.is_some(),
                        }));
                    }
                }
                Ok(Value::Array(contexts))
            }
            Op::BiDiNavigate { context, url } => {
                match self.resolve_bidi_context(&context) {
                    Some((index, child)) => {
                        let timeout =
                            self.timeouts.page_load_ms.map(Duration::from_millis);
                        let wait = self.wait_strategy;
                        let before_url = match child {
                            Some(context_id) => self.windows[index]
                                .page
                                .child_contexts()
                                .into_iter()
                                .find(|entry| {
                                    entry.context_id == context_id
                                })
                                .map(|entry| entry.url)
                                .unwrap_or_default(),
                            None => self.windows[index].page.url(),
                        };
                        // Same-document fragment navigation:
                        // fragmentNavigated only, no
                        // navigationStarted/load.
                        // Same fragment counts too (round 9):
                        // navigating #foo -> #foo is a
                        // fragment navigation, not a reload.
                        let fragment_only = !before_url.is_empty()
                            && before_url != "about:blank"
                            && before_url.split('#').next()
                                == url.split('#').next()
                            && (url.contains('#')
                                || before_url.contains('#'));
                        let navigation = if fragment_only {
                            None
                        } else {
                            Some(self.record_navigation_started(
                                &context, &url,
                            ))
                        };
                        let navigated = match child {
                            Some(context_id) => self.windows[index]
                                .page
                                .navigate_context(context_id, &url)
                                .await
                                .map(|_| ()),
                            None if fragment_only => {
                                // Same-document: set the
                                // fragment in place (history
                                // entry + hashchange) instead
                                // of refetching the document.
                                // The diff event is suppressed;
                                // the handler below reports
                                // fragmentNavigated once.
                                self.bidi_history_suppress.insert(
                                    context.clone(),
                                    url.clone(),
                                );
                                let fragment = url
                                    .split_once('#')
                                    .map(|(_, rest)| rest)
                                    .unwrap_or_default();
                                let script = format!(
                                    "location.hash = {}; \
                                     return location.href;",
                                    serde_json::to_string(fragment)
                                        .unwrap()
                                );
                                self.windows[index]
                                    .page
                                    .execute_sync(&script, &json!([]))
                                    .await
                                    .map(|_| ())
                            }
                            None => self.windows[index]
                                .page
                                .goto(&url, timeout, wait)
                                .await,
                        };
                        match navigated {
                            Ok(()) => {
                                let final_url = match child {
                                    Some(context_id) => self.windows[index]
                                        .page
                                        .child_contexts()
                                        .into_iter()
                                        .find(|entry| {
                                            entry.context_id == context_id
                                        })
                                        .map(|entry| entry.url)
                                        .unwrap_or_else(|| {
                                            self.windows[index].page.url()
                                        }),
                                    None => self.windows[index].page.url(),
                                };
                                let navigation = match navigation {
                                    Some(navigation) => {
                                        self.record_navigation_finished(
                                            &context,
                                            &final_url,
                                            &navigation,
                                        );
                                        json!(navigation)
                                    }
                                    None => {
                                        let navigation =
                                            self.next_navigation_id();
                                        self.bidi_last_navigation
                                            .insert(
                                                context.clone(),
                                                navigation.clone(),
                                            );
                                        self.record_bidi_event(
                                            "browsingContext.fragmentNavigated",
                                            json!({
                                                "context": context,
                                                "navigation": navigation,
                                                "url": final_url,
                                                "timestamp": now_unix_ms(),
                                            }),
                                        );
                                        json!(navigation)
                                    }
                                };
                                self.sync_bidi_snapshot_entry(&context);
                                Ok(json!({
                                    "navigation": navigation,
                                    "url": final_url,
                                }))
                            }
                            Err(e) => {
                                self.record_bidi_event(
                                    "browsingContext.navigationFailed",
                                    json!({
                                        "context": context,
                                        "navigation": navigation,
                                        "url": url,
                                        "timestamp": now_unix_ms(),
                                    }),
                                );
                                Err(WdError::from(e))
                            }
                        }
                    }
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiReload {
                context,
                ignore_cache,
            } => match self.resolve_bidi_context(&context) {
                Some((index, child)) => {
                    // ignoreCache (round 7): enable the real
                    // cache-bypass surface for this reload only,
                    // then restore the previous cache behavior.
                    let previous_bypass = self.windows[index]
                        .page
                        .emulation()
                        .lock()
                        .unwrap()
                        .cache_bypass;
                    if ignore_cache && !previous_bypass {
                        self.windows[index].page.set_cache_bypass(true);
                    }
                    let refreshed = match child {
                        Some(context_id) => self.windows[index]
                            .page
                            .reload_context(context_id)
                            .await
                            .map(|_| ()),
                        None => self.windows[index].page.refresh().await,
                    };
                    if ignore_cache && !previous_bypass {
                        self.windows[index].page.set_cache_bypass(false);
                    }
                    match refreshed {
                    Ok(()) => {
                        let url = match child {
                            Some(context_id) => self.windows[index]
                                .page
                                .child_contexts()
                                .into_iter()
                                .find(|entry| entry.context_id == context_id)
                                .map(|entry| entry.url)
                                .unwrap_or_else(|| {
                                    self.windows[index].page.url()
                                }),
                            None => self.windows[index].page.url(),
                        };
                        let navigation =
                            self.record_navigation_events(&context, &url);
                        self.sync_bidi_snapshot_entry(&context);
                        Ok(json!({"navigation": navigation, "url": url}))
                    }
                        Err(e) => Err(WdError::from(e)),
                    }
                }
                None => Err(WdError::new(
                    404,
                    "no such frame",
                    format!("no browsing context {context:?}"),
                )),
            },
            Op::BiDiTraverse { context, delta } => {
                match self.resolve_bidi_context(&context) {
                    Some((index, Some(context_id))) => self.windows[index]
                        .page
                        .traverse_context(context_id, delta)
                        .await
                        .map(|_| Value::Null)
                        .map_err(WdError::from),
                    Some((index, None)) => {
                        let steps = delta.unsigned_abs().min(50);
                        let mut result = Ok(());
                        for _ in 0..steps {
                            result = if delta < 0 {
                                self.windows[index].page.back().await
                            } else {
                                self.windows[index].page.forward().await
                            };
                            if result.is_err() {
                                break;
                            }
                        }
                        result.map(|_| Value::Null).map_err(WdError::from)
                    }
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiActivate { context } => {
                match self.resolve_bidi_context(&context) {
                    Some((_, Some(_))) => Err(WdError::invalid_argument(
                        "browsingContext.activate requires a top-level \
                         browsing context",
                    )),
                    Some((index, None)) => {
                        self.current = Some(index);
                        Ok(Value::Null)
                    }
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiCloseContext { context, prompt_unload } => {
                match self.resolve_bidi_context(&context) {
                    Some((_, Some(_))) => Err(WdError::invalid_argument(
                        "browsingContext.close requires a top-level \
                         browsing context",
                    )),
                    Some((index, None)) => {
                        // promptUnload=true runs beforeunload and
                        // the handler decides (ignore blocks until
                        // handleUserPrompt; dismiss cancels the
                        // close). promptUnload false/absent closes
                        // without firing it at all.
                        if prompt_unload
                            && !self.windows[index].page.run_beforeunload()
                        {
                            return (Err(WdError::new(
                                500,
                                "unknown error",
                                "browsingContext.close canceled by \
                                 beforeunload prompt",
                            )), false);
                        }
                        self.windows[index].page.fire_pagehide();
                        self.windows.remove(index);
                        if self.current == Some(index) {
                            self.current = None;
                        } else if let Some(current) = self.current {
                            if current > index {
                                self.current = Some(current - 1);
                            }
                        }
                        let handles: Vec<String> = self
                            .windows
                            .iter()
                            .map(|w| w.handle.clone())
                            .collect();
                        if handles.is_empty() {
                            return (Ok(json!(handles)), true);
                        }
                        Ok(json!(handles))
                    }
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiScreenshot { context } => {
                // A child context captures its own viewport (the
                // owner element's content box), never the
                // top-level page: returning the top raster here
                // made every child capture the wrong size and
                // document-origin clips read parent pixels.
                // scale/viewport let the BiDi layer stitch
                // document rects in child CSS pixels.
                match self.resolve_bidi_context(&context) {
                Some((index, child)) => self.windows[index]
                    .page
                    .screenshot_context_png(child.unwrap_or(0))
                    .await
                    .map(|(png, scale, viewport)| {
                        json!({
                            "data": base64::engine::general_purpose::STANDARD
                                .encode(png),
                            "scale": scale,
                            "viewportWidth": viewport.0,
                            "viewportHeight": viewport.1,
                        })
                    })
                    .map_err(WdError::from),
                None => Err(WdError::new(
                    404,
                    "no such frame",
                    format!("no browsing context {context:?}"),
                )),
                }
            },
            Op::BiDiPrint { context, options } => {
                match self.resolve_bidi_context(&context) {
                    Some((index, _)) => match parse_print_options(&options) {
                        Ok(print_options) => self.windows[index]
                            .page
                            .print_pdf(&print_options)
                            .await
                            .map(|pdf| {
                                json!(base64::engine::general_purpose::STANDARD
                                    .encode(pdf))
                            })
                            .map_err(WdError::from),
                        Err(e) => Err(e),
                    },
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiSetViewport { context, width, height } => {
                match self.resolve_bidi_context(&context) {
                    Some((_, Some(_))) => Err(WdError::invalid_argument(
                        "browsingContext.setViewport requires a \
                         top-level browsing context",
                    )),
                    Some((index, None)) => {
                        if width <= 0.0 || height <= 0.0 {
                            Err(WdError::invalid_argument(
                                "viewport width/height must be positive",
                            ))
                        } else {
                            self.windows[index]
                                .page
                                .set_viewport(width as f32, height as f32);
                            Ok(Value::Null)
                        }
                    }
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiEvaluate { context, script, args, await_promise } => {
                match self.resolve_bidi_context(&context) {
                    Some((index, child)) => {
                        let page = &mut self.windows[index].page;
                        if !page.has_js() {
                            if let Err(e) = page.ensure_js().await {
                                return (Err(WdError::from(e)), false);
                            }
                        }
                        if await_promise {
                            let timeout = Duration::from_millis(
                                self.timeouts.script_ms.unwrap_or(600_000),
                            );
                            page.execute_async_in_context(
                                child.unwrap_or(0),
                                &script,
                                &args,
                                timeout,
                            )
                            .await
                            .map_err(WdError::from)
                        } else {
                            let timeout = Duration::from_millis(
                                self.timeouts.script_ms.unwrap_or(600_000),
                            );
                            page.execute_sync_in_context(
                                child.unwrap_or(0),
                                &script,
                                &args,
                                timeout,
                            )
                            .await
                            .map_err(WdError::from)
                        }
                    }
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiAddPreload { id, declaration, args, contexts } => {
                self.preload_scripts.push(PreloadScript {
                    id,
                    declaration,
                    args,
                    contexts,
                });
                self.sync_preload_scripts();
                Ok(Value::Null)
            }
            Op::BiDiRemovePreload { id } => {
                let before = self.preload_scripts.len();
                self.preload_scripts.retain(|script| script.id != id);
                self.sync_preload_scripts();
                Ok(json!(self.preload_scripts.len() != before))
            }
            Op::BiDiPoll { after } => Ok(self.bidi_poll(after).await),
            Op::BiDiEnableLog => {
                self.log_hook_enabled = true;
                Ok(Value::Null)
            }
            Op::BiDiActions { context, payload } => {
                match self.resolve_bidi_context(&context) {
                    Some((index, child)) => {
                        self.current = Some(index);
                        self.page_mut()
                            .perform_actions_in_context(
                                child.unwrap_or(0),
                                &payload,
                            )
                            .await
                            .map(|_| Value::Null)
                            .map_err(WdError::from)
                    }
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiReleaseActions { context } => {
                match self.resolve_bidi_context(&context) {
                    Some((index, child)) => {
                        self.current = Some(index);
                        self.page_mut()
                            .release_actions_in_context(child.unwrap_or(0))
                            .await
                            .map(|_| Value::Null)
                            .map_err(WdError::from)
                    }
                    None => Err(WdError::new(
                        404,
                        "no such frame",
                        format!("no browsing context {context:?}"),
                    )),
                }
            }
            Op::BiDiAddIntercept {
                phases,
                patterns,
                contexts,
                user_contexts,
            } => {
                // Register every window's page id -> context
                // so intercept scoping and paused-event
                // context are exact per tab.
                {
                    let intercept = self.browser.intercept();
                    let mut guard = intercept.lock().unwrap();
                    for window in &self.windows {
                        guard.page_contexts.insert(
                            window.page.page_id().to_string(),
                            (
                                window.handle.clone(),
                                window.user_context.clone(),
                            ),
                        );
                    }
                }
                let id = self
                    .browser
                    .intercept()
                    .lock()
                    .unwrap()
                    .add_bidi_intercept(
                        phases,
                        patterns,
                        contexts,
                        user_contexts,
                    );
                for window in &mut self.windows {
                    window.page.wire_interception();
                }
                Ok(json!({"intercept": id}))
            }
            Op::BiDiRemoveIntercept { id } => {
                let removed = self
                    .browser
                    .intercept()
                    .lock()
                    .unwrap()
                    .remove_bidi_intercept(&id);
                if removed {
                    // Re-sync the engine phase mask so later
                    // requests are not paused at a phase no
                    // intercept wants anymore. Already-paused
                    // requests stay paused (spec); a following
                    // navigation supersedes them.
                    for window in &mut self.windows {
                        window.page.wire_interception();
                    }
                }
                if removed {
                    Ok(Value::Null)
                } else {
                    Err(WdError::invalid_argument(format!(
                        "no such intercept {id:?}"
                    )))
                }
            }
            Op::BiDiContinueRequest { .. }
            | Op::BiDiFailRequest { .. }
            | Op::BiDiProvideResponse { .. }
            | Op::BiDiContinueResponse { .. }
            | Op::BiDiContinueWithAuth { .. } => {
                // Normally served off-thread in session_command;
                // reaching here means no paused request exists.
                Err(WdError::invalid_argument(
                    "no such paused request (it may have completed                      or the 120s safety timeout continued it)",
                ))
            }
            Op::BiDiSetCacheBehavior {
                bypass,
                contexts,
                user_contexts,
            } => {
                for window in &mut self.windows {
                    if context_scope_matches(&contexts, &window.handle)
                        && (user_contexts.is_empty()
                            || user_contexts
                                .contains(&window.user_context))
                    {
                        window.page.set_cache_bypass(bypass);
                    }
                }
                Ok(Value::Null)
            }
            Op::BiDiSetBypassCsp {
                bypass,
                contexts,
                user_contexts,
            } => {
                for window in &mut self.windows {
                    if context_scope_matches(&contexts, &window.handle)
                        && (user_contexts.is_empty()
                            || user_contexts
                                .contains(&window.user_context))
                    {
                        window.page.set_bypass_csp(bypass);
                    }
                }
                Ok(Value::Null)
            }
            Op::BiDiSetTouchOverride {
                max_touch_points,
                contexts,
                user_contexts,
            } => {
                for window in &mut self.windows {
                    if context_scope_matches(&contexts, &window.handle)
                        && (user_contexts.is_empty()
                            || user_contexts
                                .contains(&window.user_context))
                    {
                        window.page.set_touch_points(max_touch_points);
                    }
                }
                Ok(Value::Null)
            }
            Op::BiDiSetExtraHeaders { headers, contexts } => {
                let map: std::collections::HashMap<String, String> =
                    headers.into_iter().collect();
                // Stored per window so client-hints headers merge
                // over them instead of clobbering (round 100% C1).
                let targets: Vec<usize> = self
                    .windows
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| {
                        context_scope_matches(&contexts, &w.handle)
                    })
                    .map(|(i, _)| i)
                    .collect();
                for index in targets {
                    self.windows[index].extra_headers = map.clone();
                    self.apply_overrides_to(index).await;
                }
                Ok(Value::Null)
            }
            // Round 100% (C1): layered emulation overrides.
            Op::BiDiEmulationOverride {
                kind,
                value,
                contexts,
                user_contexts,
            } => {
                {
                    let layers = self
                        .emulation_overrides
                        .entry(kind.clone())
                        .or_default();
                    if contexts.is_empty() && user_contexts.is_empty() {
                        layers.global = if value.is_null() {
                            None
                        } else {
                            Some(value.clone())
                        };
                    }
                    for context in &contexts {
                        if value.is_null() {
                            layers.contexts.remove(context);
                        } else {
                            layers
                                .contexts
                                .insert(context.clone(), value.clone());
                        }
                    }
                    for user_context in &user_contexts {
                        if value.is_null() {
                            layers.user_contexts.remove(user_context);
                        } else {
                            layers.user_contexts.insert(
                                user_context.clone(),
                                value.clone(),
                            );
                        }
                    }
                }
                for index in 0..self.windows.len() {
                    self.apply_overrides_to(index).await;
                }
                Ok(Value::Null)
            }
            Op::BiDiAddDataCollector { params } => {
                self.next_collector += 1;
                let id = format!("collector-{}", self.next_collector);
                let mut collector = params;
                collector["collector"] = json!(id);
                collector["disowned"] = json!([]);
                self.bidi_collectors.push(collector);
                Ok(json!({"collector": id}))
            }
            Op::BiDiGetData { params } => {
                let collector_id = params
                    .get("collector")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let request_id = params
                    .get("request")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let data_type = params
                    .get("dataType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("response")
                    .to_string();
                let Some(collector) = self
                    .bidi_collectors
                    .iter()
                    .find(|c| {
                        c.get("collector").and_then(|v| v.as_str())
                            == Some(&collector_id)
                    })
                    .cloned()
                else {
                    return (Err(WdError::invalid_argument(format!(
                        "no such data collector {collector_id:?}"
                    ))), false);
                };
                if collector
                    .get("disowned")
                    .and_then(|v| v.as_array())
                    .map(|list| {
                        list.iter().any(|v| v.as_str() == Some(&request_id))
                    })
                    .unwrap_or(false)
                {
                    return (Err(WdError::invalid_argument(
                        "data for this request was disowned",
                    )), false);
                }
                let capture_id = request_id
                    .strip_prefix("request-")
                    .and_then(|n| n.rsplit('-').next())
                    .and_then(|n| n.parse::<u64>().ok());
                let mut found: Option<Vec<u8>> = None;
                if let Some(capture_id) = capture_id {
                    for window in &mut self.windows {
                        let entries =
                            window.page.capture().store().entries();
                        if let Some(entry) =
                            entries.iter().find(|e| e.id == capture_id)
                        {
                            found = if data_type == "request" {
                                entry
                                    .request
                                    .body
                                    .as_ref()
                                    .map(|b| b.bytes.clone())
                            } else {
                                entry
                                    .response
                                    .as_ref()
                                    .and_then(|r| r.body.as_ref())
                                    .map(|b| b.bytes.clone())
                            };
                            break;
                        }
                    }
                }
                match found {
                    Some(bytes) => {
                        let max = collector
                            .get("maxEncodedDataSize")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as usize);
                        let bytes = match max {
                            Some(max) if bytes.len() > max => {
                                bytes[..max].to_vec()
                            }
                            _ => bytes,
                        };
                        Ok(json!({"bytes": {
                            "type": "base64",
                            "value": base64::engine::general_purpose::STANDARD
                                .encode(&bytes),
                        }}))
                    }
                    None => Err(WdError::invalid_argument(format!(
                        "no collected {data_type} data for request                          {request_id:?} (unknown request, no body, or                          capture disabled)"
                    ))),
                }
            }
            Op::BiDiDisownData { params } => {
                let collector_id = params
                    .get("collector")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let request_id = params
                    .get("request")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let data_type = params
                    .get("dataType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("response")
                    .to_string();
                match self.bidi_collectors.iter_mut().find(|c| {
                    c.get("collector").and_then(|v| v.as_str())
                        == Some(&collector_id)
                }) {
                    Some(collector) => {
                        if let Some(list) = collector
                            .get_mut("disowned")
                            .and_then(|v| v.as_array_mut())
                        {
                            list.push(json!(request_id));
                        }
                        let _ = data_type;
                        Ok(Value::Null)
                    }
                    None => Err(WdError::invalid_argument(format!(
                        "no such data collector {collector_id:?}"
                    ))),
                }
            }
            Op::BiDiRemoveDataCollector { id } => {
                let before = self.bidi_collectors.len();
                self.bidi_collectors.retain(|c| {
                    c.get("collector").and_then(|v| v.as_str())
                        != Some(&id)
                });
                if self.bidi_collectors.len() != before {
                    Ok(Value::Null)
                } else {
                    Err(WdError::invalid_argument(format!(
                        "no such data collector {id:?}"
                    )))
                }
            }
            Op::BiDiCreateUserContext { params } => {
                if params.get("unhandledPromptBehavior").is_some() {
                    return (Err(WdError::unsupported(
                        "per-user-context unhandledPromptBehavior:                          dialogs are shared across the session",
                    )), false);
                }
                let accept = params
                    .get("acceptInsecureCerts")
                    .and_then(|v| v.as_bool());
                let proxy = params.get("proxy").map(|proxy| {
                    if proxy.is_null() {
                        None
                    } else {
                        proxy
                            .get("proxyType")
                            .and_then(|v| v.as_str())
                            .and_then(|kind| match kind {
                                "direct" => None,
                                _ => proxy
                                    .get("httpProxy")
                                    .and_then(|v| v.as_str())
                                    .map(|host| {
                                        format!("http://{host}")
                                    }),
                            })
                    }
                });
                match self.browser.new_user_context(accept, proxy) {
                    Ok(browser) => {
                        self.next_user_context += 1;
                        let id =
                            format!("user-context-{}", self.next_user_context);
                        self.user_contexts.insert(id.clone(), browser);
                        Ok(json!({"userContext": id}))
                    }
                    Err(e) => Err(WdError::from(e)),
                }
            }
            Op::BiDiRemoveUserContext { id } => {
                if id == "default" {
                    return (Err(WdError::invalid_argument(
                        "the default user context cannot be removed",
                    )), false);
                }
                if self.user_contexts.remove(&id).is_none() {
                    return (Err(WdError::invalid_argument(format!(
                        "no such user context {id:?}"
                    ))), false);
                }
                self.windows.retain(|w| w.user_context != id);
                if self.current
                    .map(|i| i >= self.windows.len())
                    .unwrap_or(false)
                {
                    self.current = if self.windows.is_empty() {
                        None
                    } else {
                        Some(0)
                    };
                }
                Ok(Value::Null)
            }
            Op::BiDiGetUserContexts => {
                let mut contexts =
                    vec![json!({"userContext": "default"})];
                for id in self.user_contexts.keys() {
                    contexts.push(json!({"userContext": id}));
                }
                Ok(json!({"userContexts": contexts}))
            }
            // Round 100% (C1): storage partitions. A context
            // partition addresses the jar of that context's user
            // context; a storageKey partition addresses a user
            // context's jar, optionally scoped to cookies visible
            // to `sourceOrigin`. Declared limit: jars are not
            // sub-partitioned by source origin (no CHIPS-style
            // origin keying for unpartitioned cookies), so a
            // cookie set under one sourceOrigin is visible under
            // another when its domain matches that origin too.
            Op::BiDiStorage { action, partition, cookie } => {
                let (user_context, source_origin, partition_key) =
                    match partition.get("type").and_then(|v| v.as_str()) {
                        None => (
                            "default".to_string(),
                            None,
                            json!({"userContext": "default"}),
                        ),
                        Some("context") => {
                            let context = partition
                                .get("context")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default();
                            match self
                                .windows
                                .iter()
                                .find(|w| w.handle == context)
                            {
                                Some(window) => {
                                    let uc = window.user_context.clone();
                                    (
                                        uc.clone(),
                                        None,
                                        json!({"userContext": uc}),
                                    )
                                }
                                None => {
                                    return (Err(WdError::new(
                                        404,
                                        "no such frame",
                                        format!(
                                            "no such browsing context {context:?}"
                                        ),
                                    )), false);
                                }
                            }
                        }
                        Some("storageKey") => {
                            let uc = partition
                                .get("userContext")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let origin = partition
                                .get("sourceOrigin")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let mut key = json!({});
                            if let Some(uc) = &uc {
                                key["userContext"] = json!(uc);
                            }
                            if let Some(origin) = &origin {
                                key["sourceOrigin"] = json!(origin);
                            }
                            if key.as_object().is_some_and(|o| o.is_empty())
                            {
                                key = json!({"userContext": "default"});
                            }
                            (
                                uc.unwrap_or_else(|| "default".to_string()),
                                origin,
                                key,
                            )
                        }
                        Some(other) => {
                            return (Err(WdError::invalid_argument(
                                format!(
                                    "partition type must be context/storageKey, got {other:?}"
                                ),
                            )), false);
                        }
                    };
                let browser = if user_context == "default" {
                    &self.browser
                } else {
                    match self.user_contexts.get(&user_context) {
                        Some(browser) => browser,
                        None => {
                            return (Err(WdError::invalid_argument(
                                format!(
                                    "no such user context {user_context:?}"
                                ),
                            )), false);
                        }
                    }
                };
                let origin_host = source_origin.as_deref().and_then(|o| {
                    o.split("://").nth(1).map(|rest| {
                        rest.split(['/', ':'])
                            .next()
                            .unwrap_or_default()
                            .to_lowercase()
                    })
                });
                let visible = |c: &Cookie| -> bool {
                    match &origin_host {
                        None => true,
                        Some(host) => {
                            let domain = c
                                .domain
                                .trim_start_matches('.')
                                .to_lowercase();
                            host == &domain
                                || host.ends_with(&format!(".{domain}"))
                        }
                    }
                };
                match action.as_str() {
                    "get" => {
                        let cookies: Vec<Value> = browser
                            .all_cookies()
                            .iter()
                            .filter(|c| visible(c))
                            .map(cookie_to_json)
                            .collect();
                        Ok(json!({
                            "cookies": cookies,
                            "partitionKey": partition_key,
                        }))
                    }
                    "set" => {
                        let parsed = Cookie {
                            name: cookie
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            value: cookie
                                .get("value")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            domain: cookie
                                .get("domain")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            path: cookie
                                .get("path")
                                .and_then(|v| v.as_str())
                                .unwrap_or("/")
                                .to_string(),
                            secure: cookie
                                .get("secure")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            http_only: cookie
                                .get("httpOnly")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            expiry: cookie
                                .get("expiry")
                                .and_then(|v| v.as_i64()),
                            same_site: cookie
                                .get("sameSite")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                            partitioned: false,
                        };
                        match browser.set_cookie_direct(&parsed) {
                            Ok(()) => Ok(json!({
                                "partitionKey": partition_key,
                            })),
                            Err(e) => Err(WdError::from(e)),
                        }
                    }
                    "deleteAll" => {
                        for c in browser.all_cookies() {
                            if visible(&c) {
                                browser
                                    .delete_cookie_direct(&c.name, &c.domain);
                            }
                        }
                        Ok(json!({"partitionKey": partition_key}))
                    }
                    "deleteOne" => {
                        let name = cookie
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let domain = cookie
                            .get("domain")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        browser.delete_cookie_direct(name, domain);
                        Ok(json!({"partitionKey": partition_key}))
                    }
                    other => Err(WdError::invalid_argument(format!(
                        "unknown storage action {other:?}"
                    ))),
                }
            }
            Op::BiDiCreateContext { kind, user_context } => {
                if self.windows.len() >= MAX_WINDOWS {
                    return (Err(WdError::unsupported(format!(
                        "maximum {MAX_WINDOWS} windows per session"
                    ))), false);
                }
                let mut page = if user_context == "default" {
                    self.browser.new_page()
                } else {
                    match self.user_contexts.get(&user_context) {
                        Some(browser) => browser.new_page(),
                        None => {
                            return (Err(WdError::invalid_argument(
                                format!(
                                    "no such user context {user_context:?}"
                                ),
                            )), false);
                        }
                    }
                };
                let timeout =
                    self.timeouts.page_load_ms.map(Duration::from_millis);
                if let Err(e) = page
                    .goto("about:blank", timeout, self.wait_strategy)
                    .await
                {
                    return (Err(WdError::from(e)), false);
                }
                let handle = self.new_window_handle();
                let restore_rect = page.viewport();
                self.windows.push(Window {
                    handle: handle.clone(),
                    page,
                    name: String::new(),
                    script_opened: false,
            opener: None,
            planned_navigation: false,
                    state: WindowState::Normal,
                    restore_rect,
                    user_context,
                    extra_headers: HashMap::new(),
                    frame_closed: false,
                    frame_closed_depth: None,
                    frame_path: Vec::new(),
                    geometry_dirty: true,
                });
                let _ = kind;
                let index = self.windows.len() - 1;
                self.apply_overrides_to(index).await;
                Ok(json!({"handle": handle}))
            }
            Op::SetDownloadBehavior { denied, folder } => {
                self.downloads_denied = denied;
                if let Some(folder) = folder {
                    self.download_dir = std::path::PathBuf::from(folder);
                }
                Ok(Value::Null)
            }
            Op::DeleteSession => {
                // Deleting the session unloads every window:
                // beforeunload handlers run and the prompt is
                // auto-accepted (never blocks the delete).
                for window in &mut self.windows {
                    window.page.run_beforeunload_auto();
                }
                self.browser.save_storage();
                if self.download_dir_owned {
                    let _ = std::fs::remove_dir_all(&self.download_dir);
                }
                tracing::info!(
                    target: "rapidon_driver",
                    session = %self.session_id,
                    "session deleted; storage saved"
                );
                return (Ok(Value::Null), true);
            }
        };
        (result, false)
    }

    fn current_handle(&self) -> String {
        self.current
            .and_then(|index| self.windows.get(index))
            .map(|window| window.handle.clone())
            .unwrap_or_default()
    }

    /// Resolve driver sentinels in a classic execute result:
    /// a promise token (poll until it settles or the script
    /// timeout), a named error, or window-proxy references
    /// (mapped to real handles after draining window opens).
    async fn resolve_execute_result(
        &mut self,
        value: Value,
        timeout: Duration,
    ) -> WdResult {
        // Classic results cross the engine protocol as one
        // driver-encoded JSON string (see __driver_encode).
        let value = match value
            .get("__rapidon_driver_json")
            .and_then(|v| v.as_str())
        {
            Some(encoded) => serde_json::from_str(encoded)
                .unwrap_or(Value::Null),
            None => value,
        };
        if let Some(token) = value
            .get("__rapidon_driver_promise")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
        {
            let token_js = serde_json::to_string(&token).unwrap();
            let check = format!(
                "var __s = (window.__rapidon_driver_promises || \
                   {{}})[{token_js}]; \
                 if (!__s) return {{__rapidon_driver_error: \
                   {{error: 'javascript error', message: \
                     'promise result lost (page navigated?)'}}}}; \
                 if (!__s.done) \
                   return {{__rapidon_driver_pending: true}}; \
                 delete window.__rapidon_driver_promises[{token_js}]; \
                 if (__s.error) \
                   return {{__rapidon_driver_error: __s.error}}; \
                 return {{__rapidon_driver_json: __s.value}};"
            );
            let deadline = std::time::Instant::now() + timeout;
            loop {
                let polled = self
                    .page_mut()
                    .execute_sync_with_timeout(
                        &check,
                        &json!([]),
                        Duration::from_secs(5),
                    )
                    .await
                    .map_err(WdError::from)?;
                let pending = polled
                    .get("__rapidon_driver_pending")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !pending {
                    return Box::pin(
                        self.resolve_execute_result(polled, timeout),
                    )
                    .await;
                }
                if std::time::Instant::now() >= deadline {
                    return Err(WdError::new(
                        500,
                        "script timeout",
                        format!(
                            "script did not complete within {}ms",
                            timeout.as_millis()
                        ),
                    ));
                }
                self.page_mut().settle(20).await;
            }
        }
        if let Some(error) = value.get("__rapidon_driver_error") {
            let name = error
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("javascript error");
            let message = error
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("javascript error")
                .to_string();
            let (status, name): (u16, &'static str) = match name {
                "detached shadow root" => (404, "detached shadow root"),
                "no such window" => (404, "no such window"),
                "no such frame" => (404, "no such frame"),
                "stale element reference" => {
                    (404, "stale element reference")
                }
                "no such element" => (404, "no such element"),
                "invalid argument" => (400, "invalid argument"),
                "element not interactable" => {
                    (400, "element not interactable")
                }
                "invalid element state" => (400, "invalid element state"),
                _ => (500, "javascript error"),
            };
            return Err(WdError::new(status, name, message));
        }
        let mut value = value;
        if Self::contains_window_proxy(&value) {
            // The opened window registers through the proxy
            // queue; drain it, then map proxy ids to handles.
            self.drain_queues().await;
            self.replace_window_proxies(&mut value);
        }
        Ok(value)
    }

    fn contains_window_proxy(value: &Value) -> bool {
        match value {
            Value::Object(map) => {
                map.contains_key("__rapidon_driver_window_proxy")
                    || map.values().any(Self::contains_window_proxy)
            }
            Value::Array(items) => {
                items.iter().any(Self::contains_window_proxy)
            }
            _ => false,
        }
    }

    fn replace_window_proxies(&self, value: &mut Value) {
        match value {
            Value::Object(map) => {
                if let Some(proxy_id) = map
                    .get("__rapidon_driver_window_proxy")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                {
                    if let Some(handle) = self.resolve_proxy(&proxy_id) {
                        *value = json!({WINDOW_KEY: handle});
                        return;
                    }
                }
                for item in map.values_mut() {
                    self.replace_window_proxies(item);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.replace_window_proxies(item);
                }
            }
            _ => {}
        }
    }

    /// Run a driver-owned classic element algorithm as page
    /// script with the element as arguments[0]. The classic
    /// algorithms (attribute/tag-name/enabled/clear/property)
    /// live in the driver; the engine provides evaluation and
    /// element identity.
    async fn element_script(
        &mut self,
        id: &str,
        script: &str,
        extra_args: &[Value],
    ) -> WdResult {
        let mut args = vec![json!({ELEMENT_KEY: id})];
        args.extend(extra_args.iter().cloned());
        self.execute_classic_sync(
            script,
            &Value::Array(args),
            Duration::from_secs(30),
        )
        .await
    }

    /// W3C execute/sync in the driver: serialize the result
    /// (references, collections), await a returned promise
    /// within the script timeout, and retry with an async
    /// body when the script uses top-level await (a parse
    /// error, so nothing ran yet and the retry is exact).
    async fn execute_classic_sync(
        &mut self,
        script: &str,
        args: &Value,
        timeout: Duration,
    ) -> WdResult {
        let handle = self.current_handle();
        self.next_promise += 1;
        let token = format!("promise-{}", self.next_promise);
        let wrapped = wrap_execute_sync(script, &handle, &token, false);
        let result = self
            .page_mut()
            .execute_sync_with_timeout(&wrapped, args, timeout)
            .await;
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                let message = error.to_string();
                if message.contains("await is only valid") {
                    let wrapped =
                        wrap_execute_sync(script, &handle, &token, true);
                    self.page_mut()
                        .execute_sync_with_timeout(&wrapped, args, timeout)
                        .await
                        .map_err(WdError::from)?
                } else {
                    return Err(WdError::from(error));
                }
            }
        };
        self.resolve_execute_result(value, timeout).await
    }

    /// W3C execute/async in the driver (see wrap_execute_async).
    async fn execute_classic_async(
        &mut self,
        script: &str,
        args: &Value,
        timeout: Duration,
    ) -> WdResult {
        let handle = self.current_handle();
        let wrapped = wrap_execute_async(script, &handle);
        let value = self
            .page_mut()
            .execute_async(&wrapped, args, timeout)
            .await
            .map_err(WdError::from)?;
        self.resolve_execute_result(value, timeout).await
    }

    async fn find(
        &mut self,
        using: &str,
        value: &str,
        scope: &FindScope,
        many: bool,
    ) -> WdResult {
        // XPath ".." from the document element selects the
        // document node, which is not an element: invalid
        // selector (the engine locator returns an empty list).
        if using == "xpath" && value.trim() == ".." {
            if let FindScope::Element(id) = scope {
                let is_root = self
                    .element_script(
                        id,
                        "return arguments[0] === document.documentElement;",
                        &[],
                    )
                    .await
                    .map(|v| v.as_bool().unwrap_or(false))
                    .unwrap_or(false);
                if is_root {
                    return Err(WdError::new(
                        400,
                        "invalid selector",
                        "xpath \"..\" from the document element selects \
                         the document node, not an element",
                    ));
                }
            }
        }
        // A null implicit timeout waits indefinitely (W3C:
        // null means no timeout), it does not mean zero.
        let deadline = self
            .timeouts
            .implicit_ms
            .map(|ms| std::time::Instant::now() + Duration::from_millis(ms));
        loop {
            // Link text matches rendered text (text-transform
            // applied), which the engine's locator does not;
            // the driver locates anchors itself for these two
            // strategies, in document/element/shadow scope.
            let ids = if matches!(using, "link text" | "partial link text")
            {
                let scope_arg = match scope {
                    FindScope::Document => Value::Null,
                    FindScope::Element(id) => json!({ELEMENT_KEY: id}),
                    FindScope::Shadow(id) => json!({SHADOW_KEY: id}),
                };
                let script = format!(
                    "{DRIVER_RENDERED_TEXT_JS}\n\
                     var root = arguments[0] || document;\n\
                     var wanted = String(arguments[1])\n\
                       .replace(/\\s+/g, ' ');\n\
                     if (!arguments[2]) wanted = wanted.trim();\n\
                     var partial = arguments[2];\n\
                     var anchors = root.querySelectorAll('a');\n\
                     var out = [];\n\
                     for (var i = 0; i < anchors.length; i++) {{\n\
                       var text = __driver_rendered_text(anchors[i]);\n\
                       if (partial ? text.indexOf(wanted) !== -1\n\
                                   : text === wanted)\n\
                         out.push(anchors[i]);\n\
                     }}\n\
                     return out;"
                );
                let found = self
                    .execute_classic_sync(
                        &script,
                        &json!([scope_arg, value, using == "partial link text"]),
                        Duration::from_secs(30),
                    )
                    .await?;
                found
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| {
                                item.get(ELEMENT_KEY)
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string())
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            } else {
                self.page_mut()
                    .find_elements(using, value, scope)
                    .map_err(WdError::from)?
            };
            if !ids.is_empty()
                || deadline
                    .map(|d| std::time::Instant::now() >= d)
                    .unwrap_or(false)
            {
                if many {
                    return Ok(Value::Array(
                        ids.iter().map(|id| json!({ELEMENT_KEY: id})).collect(),
                    ));
                }
                return match ids.first() {
                    Some(id) => Ok(json!({ELEMENT_KEY: id})),
                    None => Err(WdError::new(
                        404,
                        "no such element",
                        format!("unable to locate element: {using}={value:?}"),
                    )),
                };
            }
            // Implicit wait must let page timers run (a
            // setTimeout appending the element), not just settle
            // already-queued work.
            let _ = tokio::time::timeout(
                Duration::from_millis(50),
                self.page_mut().pump_idle_turn(),
            )
            .await;
        }
    }

    fn add_cookie(&mut self, value: &Value) -> WdResult {
        let cookie = value
            .get("cookie")
            .filter(|cookie| cookie.is_object())
            .ok_or_else(|| WdError::invalid_argument("missing \"cookie\" object"))?;
        // Strict cookie field shapes: a present field with the
        // wrong type or an out-of-range value is invalid
        // argument, never silently defaulted.
        for field in ["domain", "path"] {
            if let Some(item) = cookie.get(field) {
                if !item.is_string() {
                    return Err(invalid(format!("cookie.{field} must be a string")));
                }
            }
        }
        for field in ["secure", "httpOnly", "partitioned"] {
            if let Some(item) = cookie.get(field) {
                if !item.is_boolean() {
                    return Err(invalid(format!("cookie.{field} must be a boolean")));
                }
            }
        }
        if let Some(expiry) = cookie.get("expiry") {
            if !expiry.is_null() {
                match json_integer(expiry) {
                    Some(n) if n >= 0 => {}
                    _ => {
                        return Err(invalid(
                            "cookie.expiry must be an integer in [0, 9007199254740991]",
                        ))
                    }
                }
            }
        }
        if let Some(same_site) = cookie.get("sameSite") {
            match same_site.as_str() {
                Some("Lax" | "Strict" | "None") => {}
                _ => {
                    return Err(invalid(
                        "cookie.sameSite must be \"Lax\", \"Strict\" or \"None\"",
                    ))
                }
            }
        }
        let name = cookie
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| WdError::invalid_argument("cookie.name must be a string"))?;
        let cookie_value = cookie
            .get("value")
            .and_then(|v| v.as_str())
            .ok_or_else(|| WdError::invalid_argument("cookie.value must be a string"))?;
        let parsed = Cookie {
            name: name.to_string(),
            value: cookie_value.to_string(),
            domain: cookie
                .get("domain")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            path: cookie
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            secure: cookie
                .get("secure")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            http_only: cookie
                .get("httpOnly")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            expiry: cookie.get("expiry").and_then(|v| v.as_i64()),
            same_site: cookie
                .get("sameSite")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            partitioned: cookie
                .get("partitioned")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        };
        self.page_mut()
            .add_cookie(&parsed)
            .map(|_| Value::Null)
            .map_err(|e| match e {
                EngineError::InvalidArgument(m) if m.contains("cookie domain") => {
                    WdError::new(400, "invalid cookie domain", m)
                }
                other => WdError::from(other),
            })
    }
    /// Selenium LocalFileDetector endpoint: the client sends a
    /// base64 zip of the local file; we store it under a temp
    /// directory and return the driver-host path, which the client
    /// then passes to element send keys.
    fn upload_file(&mut self, body: &Value) -> WdResult {
        let encoded = body
            .get("file")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                WdError::invalid_argument("file upload requires a base64 \"file\"")
            })?;
        // Selenium sends MIME-style base64 with embedded newlines.
        let cleaned: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
        let zip = base64::engine::general_purpose::STANDARD
            .decode(cleaned)
            .map_err(|e| {
                WdError::invalid_argument(format!("file is not valid base64: {e}"))
            })?;
        let (name, bytes) = unzip_first_file(&zip)?;
        // I5: reject traversal/absolute zip entry names outright,
        // store under a fresh private dir with create-new.
        if name.contains("..") || name.starts_with('/') || name.contains('\\') {
            return Err(WdError::invalid_argument(format!(
                "upload file name {name:?} is not a plain file name"
            )));
        }
        let base_name = download_filename(&name, None, "");
        let dir = secure_temp_dir("rapidon-upload").map_err(|e| {
            WdError::new(500, "unknown error", format!("cannot create upload dir: {e}"))
        })?;
        let path = dir.join(&base_name);
        write_file_create_new(&path, &bytes).map_err(|e| {
            WdError::new(500, "unknown error", format!("cannot store upload: {e}"))
        })?;
        Ok(json!(path.to_string_lossy()))
    }

}

// ---------------------------------------------------------------------
// Frame / print parameter parsing
// ---------------------------------------------------------------------

// ---------------------------------------------------------------------
// Classic argument validation (WPT classic A1/A3/A4 round)
//
// Strict W3C argument checking for the classic commands, done in
// the driver before the engine sees the command: malformed input
// is 400 `invalid argument`, never silently accepted (200) and
// never a 500. Reference resolution (no such element / no such
// shadow root / stale element reference) lives on Session below,
// which tracks the element/shadow ids it issued per window+frame.
// ---------------------------------------------------------------------

/// Largest integer JSON clients can round-trip (2^53 - 1); W3C
/// duration/button/timeout ranges end here.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// The value as an integer in the safe range, if it is a JSON
/// number with an integral value (2.0 yes, 2.5 no, "2" no,
/// true no).
fn json_integer(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return (n.abs() <= MAX_SAFE_INTEGER).then_some(n);
    }
    if let Some(n) = value.as_u64() {
        return (n <= MAX_SAFE_INTEGER as u64).then_some(n as i64);
    }
    let f = value.as_f64()?;
    (f.is_finite() && f.fract() == 0.0 && f.abs() <= MAX_SAFE_INTEGER as f64)
        .then_some(f as i64)
}

/// The value as a finite JSON number (booleans/strings are not
/// numbers in serde_json, matching the wire types WPT sends).
fn json_number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|f| f.is_finite())
}

fn invalid(message: impl Into<String>) -> WdError {
    WdError::invalid_argument(message)
}

/// One grapheme cluster, approximately: a base code point plus
/// its combining marks / variation selectors / emoji modifiers,
/// ZWJ-joined sequences, regional-indicator pairs, and Hangul
/// jamo L/V/T sequences count as one. Key actions require
/// exactly one (WPT: "fa" and two-cluster strings are invalid).
fn is_single_grapheme(text: &str) -> bool {
    fn is_extend(c: char) -> bool {
        let n = c as u32;
        matches!(n,
            0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD
            | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C7
            | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670
            | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED | 0x0711 | 0x0730..=0x074A
            | 0x07A6..=0x07B0 | 0x07EB..=0x07F3 | 0x0816..=0x0819
            | 0x081B..=0x0823 | 0x0825..=0x0827 | 0x0829..=0x082D
            | 0x0859..=0x085B | 0x08D3..=0x0902 | 0x093A
            | 0x093C | 0x0941..=0x0948 | 0x094D | 0x0951..=0x0957
            | 0x0962..=0x0963 | 0x0981 | 0x09BC | 0x09C1..=0x09C4
            | 0x09CD | 0x09E2..=0x09E3 | 0x0A01..=0x0A02
            | 0x0A3C | 0x0A41..=0x0A42 | 0x0A47..=0x0A48
            | 0x0A4B..=0x0A4D | 0x0A51 | 0x0A70..=0x0A71
            | 0x0A75 | 0x0A81..=0x0A82 | 0x0ABC | 0x0AC1..=0x0AC5
            | 0x0AC7..=0x0AC8 | 0x0ACD | 0x0AE2..=0x0AE3
            | 0x0B01 | 0x0B3C | 0x0B3F | 0x0B41..=0x0B44
            | 0x0B4D | 0x0B56 | 0x0B62..=0x0B63 | 0x0B82
            | 0x0BC0 | 0x0BCD | 0x0C3E..=0x0C40 | 0x0C46..=0x0C48
            | 0x0C4A..=0x0C4D | 0x0C55..=0x0C56 | 0x0C62..=0x0C63
            | 0x0C81 | 0x0CBC | 0x0CBF | 0x0CC6 | 0x0CCC..=0x0CCD
            | 0x0CE2..=0x0CE3 | 0x0D01 | 0x0D41..=0x0D44
            | 0x0D4D | 0x0D62..=0x0D63 | 0x0DCA | 0x0DD2..=0x0DD4
            | 0x0DD6 | 0x0E31 | 0x0E33 | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB3 | 0x0EB4..=0x0EB9
            | 0x0EBB..=0x0EBC
            | 0x0EC8..=0x0ECD | 0x0F18..=0x0F19 | 0x0F35
            | 0x0F37 | 0x0F39 | 0x0F71..=0x0F7E | 0x0F80..=0x0F84
            | 0x0F86..=0x0F87 | 0x0F8D..=0x0F97 | 0x0F99..=0x0FBC
            | 0x0FC6 | 0x102D..=0x1030 | 0x1032..=0x1037
            | 0x1039..=0x103A | 0x103D..=0x103E | 0x1058..=0x1059
            | 0x105E..=0x1060 | 0x1071..=0x1074 | 0x1082
            | 0x1085..=0x1086 | 0x108D | 0x109D | 0x1160..=0x11FF
            | 0x135D..=0x135F | 0x1712..=0x1714 | 0x1732..=0x1734
            | 0x1752..=0x1753 | 0x1772..=0x1773 | 0x17B4..=0x17B5
            | 0x17B7..=0x17BD | 0x17C6 | 0x17C9..=0x17D3 | 0x17DD
            | 0x180B..=0x180E | 0x18A9 | 0x1920..=0x1922
            | 0x1927..=0x1928 | 0x1932 | 0x1939..=0x193B
            | 0x1A17..=0x1A18 | 0x1A1B | 0x1A56 | 0x1A58..=0x1A5E
            | 0x1A60 | 0x1A62 | 0x1A65..=0x1A6C | 0x1A73..=0x1A7C
            | 0x1A7F | 0x1B00..=0x1B03 | 0x1B34 | 0x1B36..=0x1B3A
            | 0x1B3C | 0x1B42 | 0x1B6B..=0x1B73 | 0x1B80..=0x1B81
            | 0x1BA2..=0x1BA5 | 0x1BA8..=0x1BA9 | 0x1BAB
            | 0x1BE6 | 0x1BE8..=0x1BE9 | 0x1BED | 0x1BEF..=0x1BF1
            | 0x1C2C..=0x1C33 | 0x1C36..=0x1C37 | 0x1CD0..=0x1CD2
            | 0x1CD4..=0x1CE0 | 0x1CE2..=0x1CE8 | 0x1CED
            | 0x1CF4 | 0x1CF8..=0x1CF9 | 0x1DC0..=0x1DF5
            | 0x1DFC..=0x1DFF | 0x200C..=0x200D | 0x20D0..=0x20F0
            | 0x2CEF..=0x2CF1 | 0x2D7F | 0x2DE0..=0x2DFF
            | 0x302A..=0x302F | 0x3099..=0x309A | 0xA66F..=0xA672
            | 0xA674..=0xA67D | 0xA69E..=0xA69F | 0xA6F0..=0xA6F1
            | 0xA802 | 0xA806 | 0xA80B | 0xA825..=0xA826
            | 0xA8C4 | 0xA8E0..=0xA8F1 | 0xA926..=0xA92D
            | 0xA947..=0xA951 | 0xA980..=0xA982 | 0xA9B3
            | 0xA9B6..=0xA9B9 | 0xA9BC | 0xA9E5 | 0xAA29..=0xAA2E
            | 0xAA31..=0xAA32 | 0xAA35..=0xAA36 | 0xAA43
            | 0xAA4C | 0xAA7C | 0xAAB0 | 0xAAB2..=0xAAB4
            | 0xAAB7..=0xAAB8 | 0xAABE..=0xAABF | 0xAAC1
            | 0xAAEC..=0xAAED | 0xAAF6 | 0xABE5 | 0xABE8
            | 0xABED | 0xFB1E | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F
            | 0x101FD | 0x102E0 | 0x10376..=0x1037A
            | 0x10A01..=0x10A03 | 0x10A05..=0x10A06 | 0x10A0C..=0x10A0F
            | 0x10A38..=0x10A3A | 0x10A3F | 0x10AE5..=0x10AE6
            | 0x11001 | 0x11038..=0x11046 | 0x1107F..=0x11081
            | 0x110B3..=0x110B6 | 0x110B9..=0x110BA
            | 0x11100..=0x11102 | 0x11127..=0x1112B
            | 0x1112D..=0x11134 | 0x11173 | 0x11180..=0x11181
            | 0x111B6..=0x111BE | 0x111CA..=0x111CC
            | 0x1122F..=0x11231 | 0x11234 | 0x11236..=0x11237
            | 0x112DF | 0x112E3..=0x112EA | 0x11300..=0x11301
            | 0x1133C | 0x11340 | 0x11366..=0x1136C
            | 0x11370..=0x11374 | 0x11438..=0x1143F
            | 0x11442..=0x11444 | 0x11446 | 0x114B3..=0x114B8
            | 0x114BA | 0x114BF..=0x114C0 | 0x114C2..=0x114C3
            | 0x115B2..=0x115B5 | 0x115BC..=0x115BD | 0x115BF..=0x115C0
            | 0x115DC..=0x115DD | 0x11633..=0x1163A | 0x1163D
            | 0x1163F..=0x11640 | 0x116AB | 0x116AD
            | 0x116B0..=0x116B5 | 0x116B7 | 0x1171D..=0x1171F
            | 0x11722..=0x11725 | 0x11727..=0x1172B
            | 0x11A01..=0x11A0A | 0x11A33..=0x11A38 | 0x11A3B..=0x11A3E
            | 0x11A47 | 0x11A51..=0x11A56 | 0x11A59..=0x11A5B
            | 0x11A8A..=0x11A96 | 0x11A98..=0x11A99
            | 0x11C30..=0x11C36 | 0x11C38..=0x11C3D | 0x11C3F
            | 0x11C92..=0x11CA7 | 0x11CAA..=0x11CB0
            | 0x11CB2..=0x11CB3 | 0x11CB5..=0x11CB6
            | 0x16AF0..=0x16AF4 | 0x16B30..=0x16B36
            | 0x16F4F | 0x16F8F..=0x16F92 | 0x1BC9D..=0x1BC9E
            | 0x1BCA0..=0x1BCA3 | 0x1D167..=0x1D169
            | 0x1D173..=0x1D182 | 0x1D185..=0x1D18B
            | 0x1D1AA..=0x1D1AD | 0x1D242..=0x1D244
            | 0x1DA00..=0x1DA36 | 0x1DA3B..=0x1DA6C | 0x1DA75
            | 0x1DA84 | 0x1DA9B..=0x1DA9F | 0x1DAA1..=0x1DAAF
            | 0x1E8D0..=0x1E8D6 | 0xE0100..=0xE01EF)
            // Indic spacing marks that join the previous cluster
            // (the WPT Tamil cases) and emoji skin-tone modifiers.
            || matches!(n, 0x0903 | 0x093B | 0x093E..=0x0940
                | 0x0949..=0x094C | 0x094E..=0x094F | 0x0982..=0x0983
                | 0x09BE..=0x09C0 | 0x09C7..=0x09C8 | 0x09CB..=0x09CC
                | 0x09D7 | 0x0A03 | 0x0A3E..=0x0A40 | 0x0A83
                | 0x0ABE..=0x0AC0 | 0x0AC9 | 0x0B02..=0x0B03
                | 0x0B3E | 0x0B40 | 0x0B47..=0x0B48 | 0x0B4B..=0x0B4C
                | 0x0B57 | 0x0BBE..=0x0BBF | 0x0BC1..=0x0BC2
                | 0x0BC6..=0x0BC8 | 0x0BCA..=0x0BCC | 0x0BD7
                | 0x0C01..=0x0C03 | 0x0C41..=0x0C44 | 0x0C81..=0x0C83
                | 0x0CBE | 0x0CC0..=0x0CC4 | 0x0CC7..=0x0CC8
                | 0x0CCA..=0x0CCB | 0x0CD5..=0x0CD6 | 0x0D02..=0x0D03
                | 0x0D3E..=0x0D40 | 0x0D46..=0x0D48 | 0x0D4A..=0x0D4C
                | 0x0D57 | 0x1F3FB..=0x1F3FF)
    }
    let mut clusters = 0usize;
    let mut prev: Option<char> = None;
    let mut regional = 0usize;
    for c in text.chars() {
        let joins = match prev {
            None => false,
            Some(p) => {
                is_extend(c)
                    || p == '\u{200D}'
                    || (0x1F1E6..=0x1F1FF).contains(&(c as u32))
                        && regional % 2 == 1
            }
        };
        if !joins {
            clusters += 1;
            if clusters > 1 {
                return false;
            }
        }
        if (0x1F1E6..=0x1F1FF).contains(&(c as u32)) {
            regional += 1;
        } else if !is_extend(c) {
            regional = 0;
        }
        prev = Some(c);
    }
    clusters == 1
}

/// Validate a Perform Actions payload (`{"actions": [...]}`)
/// against the W3C input-source processing rules. Returns the
/// element ids used as action origins, for known-element
/// resolution by the caller. The engine still performs the
/// actions; this only refuses malformed input up front, so an
/// invalid sequence performs nothing.
fn validate_actions(body: &Value) -> Result<Vec<String>, WdError> {
    let sequences = body
        .get("actions")
        .and_then(|v| v.as_array())
        .ok_or_else(|| invalid("actions must be an array of input source action sequences"))?;
    let mut origins: Vec<String> = Vec::new();
    let mut seen_ids: Vec<(String, String)> = Vec::new();
    for sequence in sequences {
        let sequence = sequence
            .as_object()
            .ok_or_else(|| invalid("each action sequence must be an object"))?;
        let source_type = sequence
            .get("type")
            .and_then(|v| v.as_str())
            .filter(|t| matches!(*t, "none" | "key" | "pointer" | "wheel"))
            .ok_or_else(|| {
                invalid("action sequence type must be \"none\", \"key\", \"pointer\" or \"wheel\"")
            })?;
        let id = sequence
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| invalid("action sequence id must be a string"))?;
        if let Some((_, other_type)) = seen_ids.iter().find(|(seen, _)| seen == id) {
            if other_type != source_type {
                return Err(invalid(format!(
                    "action sequence id {id:?} is already used for a {other_type} source"
                )));
            }
        } else {
            seen_ids.push((id.to_string(), source_type.to_string()));
        }
        if source_type == "pointer" {
            if let Some(parameters) = sequence.get("parameters") {
                let parameters = parameters
                    .as_object()
                    .ok_or_else(|| invalid("pointer parameters must be an object"))?;
                if let Some(pointer_type) = parameters.get("pointerType") {
                    match pointer_type.as_str() {
                        Some("mouse" | "pen" | "touch") => {}
                        _ => {
                            return Err(invalid(
                                "pointerType must be \"mouse\", \"pen\" or \"touch\"",
                            ))
                        }
                    }
                }
            }
        }
        let actions = sequence
            .get("actions")
            .and_then(|v| v.as_array())
            .ok_or_else(|| invalid("action sequence actions must be an array"))?;
        for action in actions {
            validate_action(source_type, action, &mut origins)?;
        }
    }
    Ok(origins)
}

fn validate_duration(action: &serde_json::Map<String, Value>) -> Result<(), WdError> {
    if let Some(duration) = action.get("duration") {
        match json_integer(duration) {
            Some(n) if n >= 0 => Ok(()),
            _ => Err(invalid(
                "action duration must be an integer in [0, 9007199254740991]",
            )),
        }
    } else {
        Ok(())
    }
}

/// Origin of a pointerMove / wheel scroll: "viewport" (plus
/// "pointer" for pointerMove only), or an element reference.
/// Any other string/object shape is invalid argument; an
/// element reference is collected for known-element resolution.
fn validate_origin(
    action: &serde_json::Map<String, Value>,
    allow_pointer: bool,
    origins: &mut Vec<String>,
) -> Result<(), WdError> {
    let Some(origin) = action.get("origin") else {
        return Ok(());
    };
    match origin {
        Value::String(s) if s == "viewport" || (allow_pointer && s == "pointer") => Ok(()),
        Value::Object(map) => match map.get(ELEMENT_KEY).and_then(|v| v.as_str()) {
            Some(id) => {
                origins.push(id.to_string());
                Ok(())
            }
            None => Err(invalid(
                "action origin object must be an element reference",
            )),
        },
        _ => Err(invalid(
            "action origin must be \"viewport\", \"pointer\" or an element reference",
        )),
    }
}

fn validate_action(
    source_type: &str,
    action: &Value,
    origins: &mut Vec<String>,
) -> Result<(), WdError> {
    let action = action
        .as_object()
        .ok_or_else(|| invalid("each action must be an object"))?;
    let subtype = action
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("action type must be a string"))?;
    let allowed: &[&str] = match source_type {
        "none" => &["pause"],
        "key" => &["pause", "keyDown", "keyUp"],
        "pointer" => &[
            "pause",
            "pointerDown",
            "pointerUp",
            "pointerMove",
            "pointerCancel",
        ],
        _ => &["pause", "scroll"],
    };
    if !allowed.contains(&subtype) {
        return Err(invalid(format!(
            "action type {subtype:?} is not valid for a {source_type} source"
        )));
    }
    match subtype {
        "pause" => validate_duration(action),
        "keyDown" | "keyUp" => {
            let value = action
                .get("value")
                .and_then(|v| v.as_str())
                .ok_or_else(|| invalid("key action value must be a string"))?;
            if is_single_grapheme(value) {
                Ok(())
            } else {
                Err(invalid(
                    "key action value must be a single grapheme cluster",
                ))
            }
        }
        "pointerDown" | "pointerUp" => {
            match action.get("button").and_then(json_integer) {
                Some(n) if n >= 0 => {}
                _ => {
                    return Err(invalid(
                        "pointer button must be an integer in [0, 9007199254740991]",
                    ))
                }
            }
            validate_pointer_common(action)
        }
        "pointerMove" => {
            for coordinate in ["x", "y"] {
                match action.get(coordinate).and_then(json_number) {
                    Some(_) => {}
                    None => {
                        return Err(invalid(format!(
                            "pointerMove {coordinate} must be a number"
                        )))
                    }
                }
            }
            validate_duration(action)?;
            validate_origin(action, true, origins)?;
            validate_pointer_common(action)
        }
        "pointerCancel" => Ok(()),
        "scroll" => {
            for field in ["x", "y", "deltaX", "deltaY"] {
                match action.get(field).and_then(json_integer) {
                    Some(_) => {}
                    None => {
                        return Err(invalid(format!(
                            "wheel scroll {field} must be an integer in \\
                             [-9007199254740991, 9007199254740991]"
                        )))
                    }
                }
            }
            validate_duration(action)?;
            validate_origin(action, false, origins)
        }
        _ => unreachable!("subtype checked against the source type"),
    }
}

/// Pointer common properties (width/height/pressure/
/// tangentialPressure/twist/tiltX/tiltY/altitudeAngle/
/// azimuthAngle): type and range checked when present.
fn validate_pointer_common(
    action: &serde_json::Map<String, Value>,
) -> Result<(), WdError> {
    for dimension in ["width", "height"] {
        if let Some(value) = action.get(dimension) {
            match json_number(value) {
                Some(n) if n >= 0.0 => {}
                _ => {
                    return Err(invalid(format!(
                        "pointer {dimension} must be a non-negative number"
                    )))
                }
            }
        }
    }
    for (field, low, high) in [
        ("pressure", 0.0, 1.0),
        ("tangentialPressure", -1.0, 1.0),
        ("altitudeAngle", 0.0, std::f64::consts::FRAC_PI_2),
        ("azimuthAngle", 0.0, std::f64::consts::TAU),
    ] {
        if let Some(value) = action.get(field) {
            match json_number(value) {
                Some(n) if (low..=high).contains(&n) => {}
                _ => {
                    return Err(invalid(format!(
                        "pointer {field} must be a number in [{low}, {high}]"
                    )))
                }
            }
        }
    }
    if let Some(twist) = action.get("twist") {
        match json_integer(twist) {
            Some(n) if (0..360).contains(&n) => {}
            _ => return Err(invalid("pointer twist must be an integer in [0, 360)")),
        }
    }
    for tilt in ["tiltX", "tiltY"] {
        if let Some(value) = action.get(tilt) {
            match json_integer(value) {
                Some(n) if (-90..=90).contains(&n) => {}
                _ => {
                    return Err(invalid(format!(
                        "pointer {tilt} must be an integer in [-90, 90]"
                    )))
                }
            }
        }
    }
    Ok(())
}

/// Validate script arguments: a reference object (element /
/// shadow / frame / window key) whose value is not a string is
/// invalid argument. Returns (element ids, shadow ids) found
/// anywhere in the arguments for known-reference resolution.
/// WebAuthn Add Credential parameters: credentialId, rpId and
/// privateKey are required strings, isResidentCredential a
/// required boolean, signCount a required non-negative
/// integer, userHandle a string when present (and required
/// for resident credentials), largeBlob a string when present.
fn validate_credential_body(body: &Value) -> Result<(), WdError> {
    let Some(map) = body.as_object() else {
        return Err(invalid("credential parameters must be an object"));
    };
    for field in ["credentialId", "rpId", "privateKey"] {
        match map.get(field) {
            Some(Value::String(_)) => {}
            _ => return Err(invalid(format!("credential {field} must be a string"))),
        }
    }
    let resident = match map.get("isResidentCredential") {
        Some(Value::Bool(value)) => *value,
        _ => {
            return Err(invalid(
                "credential isResidentCredential must be a boolean",
            ))
        }
    };
    match map.get("signCount") {
        // Null means the credential has no signature counter.
        Some(Value::Null) => {}
        Some(value) => match json_integer(value) {
            Some(n) if n >= 0 => {}
            _ => {
                return Err(invalid(
                    "credential signCount must be a non-negative \
                     integer or null",
                ))
            }
        },
        None => {
            return Err(invalid(
                "credential signCount must be a non-negative \
                 integer or null",
            ))
        }
    }
    match map.get("userHandle") {
        Some(Value::String(_)) => {}
        Some(_) => return Err(invalid("credential userHandle must be a string")),
        None if resident => {
            return Err(invalid(
                "credential userHandle is required for a resident credential",
            ))
        }
        None => {}
    }
    if let Some(large_blob) = map.get("largeBlob") {
        if !large_blob.is_string() {
            return Err(invalid("credential largeBlob must be a string"));
        }
    }
    Ok(())
}

fn validate_script_args(args: &Value) -> Result<(Vec<String>, Vec<String>), WdError> {
    fn walk(
        value: &Value,
        elements: &mut Vec<String>,
        shadows: &mut Vec<String>,
    ) -> Result<(), WdError> {
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    if matches!(
                        key.as_str(),
                        ELEMENT_KEY | SHADOW_KEY | FRAME_KEY | WINDOW_KEY
                    ) {
                        let Some(id) = item.as_str() else {
                            return Err(invalid(format!(
                                "reference {key} value must be a string"
                            )));
                        };
                        if key == ELEMENT_KEY {
                            elements.push(id.to_string());
                        } else if key == SHADOW_KEY {
                            shadows.push(id.to_string());
                        }
                    } else {
                        walk(item, elements, shadows)?;
                    }
                }
                Ok(())
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, elements, shadows)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    if !args.is_array() {
        return Err(invalid("script args must be an array"));
    }
    let mut elements = Vec::new();
    let mut shadows = Vec::new();
    walk(args, &mut elements, &mut shadows)?;
    Ok((elements, shadows))
}

/// Collapse reference objects that carry extra keys to the
/// single-key reference shape the engine resolves: per W3C
/// deserialisation, an object containing an element/shadow
/// reference key is that reference, whatever else it carries.
fn normalize_script_args(args: &mut Value) {
    match args {
        Value::Object(map) => {
            for key in [ELEMENT_KEY, SHADOW_KEY] {
                if let Some(id) = map.get(key).and_then(|v| v.as_str()) {
                    let id = id.to_string();
                    *args = json!({key: id});
                    return;
                }
            }
            for item in map.values_mut() {
                normalize_script_args(item);
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize_script_args(item);
            }
        }
        _ => {}
    }
}

/// Classic execute-script (de)serialisation, implemented in
/// the driver around the engine's raw evaluation: W3C JSON
/// serialisation of results (element/shadow/window/frame
/// references, collections, own toJSON, cyclic rejection,
/// detached/stale errors) and deserialisation of window/frame
/// reference arguments. `__DRIVER_HANDLE__` is replaced with
/// the current window handle as a JS string literal.
const DRIVER_SERIALIZER_JS: &str = r#"
function __driver_error(name, message) {
  var e = new Error(message); e.__driver_error_name = name; return e;
}
function __driver_encode(v) {
  // Own JSON encoder: the result crosses the engine's
  // evaluation protocol as one string, so page modifications
  // of JSON.stringify or Array.prototype.toJSON cannot
  // hijack or break classic execute results.
  if (v === null || v === undefined) return 'null';
  var t = typeof v;
  if (t === 'boolean') return v ? 'true' : 'false';
  if (t === 'number')
    return (isFinite(v) ? String(v) : 'null');
  if (t === 'string') {
    var out = '"';
    for (var i = 0; i < v.length; i++) {
      var c = v.charCodeAt(i);
      if (c === 34) out += '\\"';
      else if (c === 92) out += '\\\\';
      else if (c === 8) out += '\\b';
      else if (c === 9) out += '\\t';
      else if (c === 10) out += '\\n';
      else if (c === 12) out += '\\f';
      else if (c === 13) out += '\\r';
      else if (c < 32 || (c >= 55296 && c <= 57343))
        out += '\\u' + ('0000' + c.toString(16)).slice(-4);
      else out += v[i];
    }
    return out + '"';
  }
  if (Array.isArray(v)) {
    var parts = [];
    for (var j = 0; j < v.length; j++) parts.push(__driver_encode(v[j]));
    return '[' + parts.join(',') + ']';
  }
  var fields = [];
  var keys = Object.keys(v);
  for (var k = 0; k < keys.length; k++)
    fields.push(__driver_encode(keys[k]) + ':' +
                __driver_encode(v[keys[k]]));
  return '{' + fields.join(',') + '}';
}
function __driver_restore_json() {
  // Driver phases run with pristine intrinsics swapped in
  // (engine PRELOAD_JS), so JSON.stringify is already the
  // builtin; this remains for documents where the preload
  // capture is unavailable. The pristine copy is captured
  // before page script runs -- the geometry hook's saved copy
  // is taken after navigation, when a page that deleted
  // JSON.stringify has already done so (WPT modified_builtins).
  try {
    if (typeof JSON.stringify !== 'function') {
      var pristine = window.__rapidon_pristine_json_stringify;
      var saved = window.__rapidon_geometry_installed;
      if (typeof pristine === 'function')
        JSON.stringify = pristine;
      else if (saved && saved.json)
        JSON.stringify = saved.json;
    }
  } catch (e) {}
}
function __driver_swap(toPristine) {
  var swap = window.__rapidon_swap_intrinsics;
  if (swap) swap(toPristine);
}
function __driver_error_payload(e) {
  if (e && e.__driver_error_name)
    return {error: e.__driver_error_name, message: String(e.message || e)};
  if (e && e.__rapidon_stale)
    return {error: 'stale element reference', message: String(e.message || e)};
  return {error: 'javascript error', message: String((e && e.stack) || e)};
}
function __driver_serialize(v, seen) {
  if (v === undefined || v === null) return null;
  // document.all is undetectable (typeof 'undefined') but is
  // a real collection of elements to serialize.
  try {
    if (typeof document !== 'undefined' && v === document.all) {
      var all = [];
      for (var ai = 0; ai < v.length; ai++)
        all.push(__driver_serialize(v[ai], seen));
      return all;
    }
  } catch (e) {
    if (e && (e.__driver_error_name || e.__rapidon_stale)) throw e;
  }
  var t = typeof v;
  if (t === 'number' || t === 'string' || t === 'boolean') return v;
  if (t !== 'object') return null;
  try {
    if (v === window) {
      var o = {}; o['window-fcc6-11e5-b4f8-330a88ab9d7f'] = __DRIVER_HANDLE__;
      return o;
    }
    // A child browsing context, named by its browsing-context
    // id -- the same id space as BiDi context ids
    // ({handle}/frame-{context}) and as the input translation
    // that resolves a frame reference back through
    // __obscura_windowForContext. This used the iframe
    // element's _frameId instead: the two counters agree only
    // until the page navigates, after which a returned frame
    // reference resolved to a stale context and no longer
    // equalled window.frames[i] (WPT arguments
    // test_element_reference[frame]).
    // A DOM element is an element reference, never a frame
    // reference: an iframe element whose initial about:blank
    // realm already exists resolves to a browsing context, but
    // returning the element itself must stay an element
    // reference (WPT back/iframe returns a just-inserted iframe
    // from execute_script and switches to it as an element).
    if (typeof Element !== 'undefined' && v instanceof Element) {
      if (!v.isConnected) {
        var se0 = new Error(
          'stale element reference: element is no longer attached to the DOM');
        se0.__rapidon_stale = true;
        throw se0;
      }
      var eo0 = {};
      eo0['element-6066-11e4-a52e-4f735466cecf'] = __rapidon_reg(v);
      return eo0;
    }
    var __cid = -1;
    try {
      if (typeof window.__obscura_contextIdForWindow === 'function')
        __cid = window.__obscura_contextIdForWindow(v);
    } catch (e) {}
    if (__cid > 0) {
      var fo = {};
      fo['frame-075b-4da1-b6ba-e579c2d3230a'] =
        __DRIVER_HANDLE__ + '/frame-' + __cid;
      return fo;
    }
    if (v.window === v) {
      if (v._id) return {__rapidon_driver_window_proxy: String(v._id)};
      var wo = {}; wo['window-fcc6-11e5-b4f8-330a88ab9d7f'] = __DRIVER_HANDLE__;
      return wo;
    }
  } catch (e) {
    if (e && e.__driver_error_name) throw e;
  }
  if (typeof Element !== 'undefined' && v instanceof Element) {
    if (!v.isConnected) {
      var se = new Error(
        'stale element reference: element is no longer attached to the DOM');
      se.__rapidon_stale = true;
      throw se;
    }
    var eo = {};
    eo['element-6066-11e4-a52e-4f735466cecf'] = __rapidon_reg(v);
    return eo;
  }
  if (typeof ShadowRoot !== 'undefined' && v instanceof ShadowRoot) {
    if (!v.host || !v.host.isConnected)
      throw __driver_error('detached shadow root',
        'shadow root host is no longer attached to the DOM');
    var so = {};
    so['shadow-6066-11e4-a52e-4f735466cecf'] = __rapidon_reg_shadow(v);
    return so;
  }
  if (v instanceof Date) return v.toISOString();
  if (typeof Node !== 'undefined' && v instanceof Node) {
    // A non-element node serializes as a plain object of its own
    // enumerable properties. A document's location is a legacy
    // unforgeable own enumerable property in browsers (WPT
    // execute_script/node test_node_type[document] requires the
    // 'location' key); this engine does not expose it as an own
    // enumerable key, so surface it explicitly as its href.
    if (v.nodeType === 9) {
      var href = '';
      try { href = String((v.location && v.location.href) || v.URL || ''); }
      catch (e) {}
      return {location: href};
    }
    return {};
  }
  seen = seen || [];
  if (seen.indexOf(v) !== -1) {
    var ce = new Error('cyclic object value cannot be serialized');
    ce.__driver_cyclic = true;
    throw ce;
  }
  if (!Array.isArray(v) &&
      Object.prototype.hasOwnProperty.call(v, 'toJSON') &&
      typeof v.toJSON === 'function') {
    var tjv = v.toJSON();
    if (tjv !== v) {
      seen.push(v);
      var tj = __driver_serialize(tjv, seen);
      seen.pop();
      return tj;
    }
    // DOMRect.toJSON returns the rect itself: fall through
    // to plain-object serialization of its fields.
  }
  var isCollection = false;
  try {
    isCollection =
      (typeof NodeList !== 'undefined' && v instanceof NodeList) ||
      (typeof HTMLCollection !== 'undefined' &&
        v instanceof HTMLCollection) ||
      (typeof HTMLAllCollection !== 'undefined' &&
        v instanceof HTMLAllCollection) ||
      (typeof DOMTokenList !== 'undefined' &&
        v instanceof DOMTokenList) ||
      (typeof FileList !== 'undefined' && v instanceof FileList) ||
      Object.prototype.toString.call(v) === '[object Arguments]';
  } catch (e) {}
  seen.push(v);
  var out;
  if (Array.isArray(v) || isCollection) {
    out = [];
    var len = v.length || 0;
    if (len < 0) len = 0;
    for (var i = 0; i < len; i++) out.push(__driver_serialize(v[i], seen));
  } else {
    out = {};
    var keys = Object.keys(v);
    for (var j = 0; j < keys.length; j++) {
      try {
        out[keys[j]] = __driver_serialize(v[keys[j]], seen);
      } catch (e) {
        if (e && (e.__driver_error_name || e.__rapidon_stale ||
                  e.__driver_cyclic)) throw e;
        out[keys[j]] = null;
      }
    }
  }
  seen.pop();
  return out;
}
function __driver_deserialize(v) {
  if (Array.isArray(v)) return v.map(__driver_deserialize);
  if (v && typeof v === 'object') {
    var proto;
    try { proto = Object.getPrototypeOf(v); }
    catch (e) { return v; }
    if (proto !== Object.prototype && proto !== null) return v;
    // A cross-origin Window proxy passes the prototype check
    // but throws on property access; it is already the value
    // the script should receive.
    var hasWindowKey, hasFrameKey;
    try {
      hasWindowKey = 'window-fcc6-11e5-b4f8-330a88ab9d7f' in v;
      hasFrameKey = 'frame-075b-4da1-b6ba-e579c2d3230a' in v;
    } catch (e) { return v; }
    if (hasWindowKey) {
      if (v['window-fcc6-11e5-b4f8-330a88ab9d7f'] === __DRIVER_HANDLE__)
        return window;
      throw __driver_error('no such window',
        'no such window: ' + v['window-fcc6-11e5-b4f8-330a88ab9d7f']);
    }
    if (hasFrameKey) {
      // The suffix is a browsing-context id (see
      // __driver_serialize); resolve it to that context's
      // window object as seen from this realm.
      var id = String(v['frame-075b-4da1-b6ba-e579c2d3230a']);
      var m = /frame-(\d+)$/.exec(id);
      if (m &&
          typeof window.__obscura_windowForContext === 'function') {
        var win = window.__obscura_windowForContext(Number(m[1]));
        if (win) return win;
      }
      throw __driver_error('no such frame', 'no such frame: ' + id);
    }
    var out = {};
    for (var k in v) out[k] = __driver_deserialize(v[k]);
    return out;
  }
  return v;
}
function __driver_await_value(v, token) {
  var store = window.__rapidon_driver_promises ||
    (window.__rapidon_driver_promises = {});
  var slot = {done: false};
  store[token] = slot;
  Promise.resolve(v).then(function(val) {
    // Serialization is driver code: pristine intrinsics, even
    // though this callback fires later in page mode.
    __driver_swap(true);
    try { slot.value = __driver_encode(__driver_serialize(val)); }
    catch (e) { slot.error = __driver_error_payload(e); }
    __driver_swap(false);
    slot.done = true;
  }, function(err) {
    slot.error = {error: 'javascript error',
                  message: String((err && err.stack) || err)};
    slot.done = true;
  });
  return {__rapidon_driver_promise: token};
}
"#;

/// W3C is-element-enabled, shared by the enabled command and
/// element clear's disabled check.
const DRIVER_ENABLED_JS: &str = r#"
function __driver_enabled(el) {
  if (el.disabled === true) return false;
  // An element in an XML document outside the XHTML
  // namespace is not a form control and reports disabled.
  try {
    var doc = el.ownerDocument;
    if (doc && (doc.contentType === 'text/xml' ||
                doc.contentType === 'application/xml'))
      return false;
  } catch (e) {}
  var tag = (el.localName || '').toLowerCase();
  var node = el;
  while (node.parentElement) {
    node = node.parentElement;
    var t = (node.localName || '').toLowerCase();
    if (t === 'fieldset' && node.hasAttribute('disabled')) {
      var legend = null;
      for (var i = 0; i < node.children.length; i++) {
        if ((node.children[i].localName || '').toLowerCase() ===
            'legend') {
          legend = node.children[i];
          break;
        }
      }
      if (!legend || !legend.contains(el)) return false;
    }
    if (t === 'optgroup' && node.hasAttribute('disabled') &&
        tag === 'option')
      return false;
    if (t === 'select' && node.hasAttribute('disabled') &&
        (tag === 'option' || tag === 'optgroup'))
      return false;
  }
  return true;
}
"#;

/// Contenteditable state from the attribute chain (the
/// engine's isContentEditable property is not implemented).
const DRIVER_CONTENTEDITABLE_JS: &str = r#"
function __driver_content_editable(el) {
  if (el.isContentEditable) return true;
  var node = el;
  while (node && node.getAttribute) {
    var value = node.getAttribute('contenteditable');
    if (value !== null) {
      value = String(value).toLowerCase();
      return value === '' || value === 'true' ||
             value === 'plaintext-only';
    }
    node = node.parentElement;
  }
  return false;
}
"#;

/// Rendered text for link-text location and get element
/// text: innerText with whitespace normalised and the
/// element's computed text-transform applied (the engine's
/// innerText does not apply text-transform).
const DRIVER_RENDERED_TEXT_JS: &str = r#"
function __driver_shadow_text(node, hidden) {
  // Compose rendered text through shadow trees and slots:
  // the engine's innerText does not include assigned nodes.
  // display:none prunes the subtree; visibility:hidden only
  // hides the element's own text -- a descendant may override
  // it back to visible, and computed style already resolves
  // inheritance, so each element re-derives the flag.
  if (node.nodeType === 3) return hidden ? '' : (node.data || '');
  if (node.nodeType !== 1 && node.nodeType !== 11) return '';
  if (node.nodeType === 1) {
    var tag = (node.localName || '').toLowerCase();
    if (tag === 'br') return hidden ? '' : ' ';
    try {
      var cs = getComputedStyle(node);
      if (cs && cs.display === 'none') return '';
      if (cs)
        hidden = cs.visibility === 'hidden' ||
                 cs.visibility === 'collapse';
    } catch (e) {}
    if (tag === 'slot' && node.assignedNodes) {
      var assigned = node.assignedNodes({flatten: true});
      if (assigned.length) {
        var out = '';
        for (var i = 0; i < assigned.length; i++)
          out += __driver_shadow_text(assigned[i], hidden);
        return out;
      }
    }
    if (node.shadowRoot) {
      var sout = '';
      var skids = node.shadowRoot.childNodes;
      for (var j = 0; j < skids.length; j++)
        sout += __driver_shadow_text(skids[j], hidden);
      return sout;
    }
  }
  var out2 = '';
  var kids = node.childNodes;
  for (var k = 0; k < kids.length; k++)
    out2 += __driver_shadow_text(kids[k], hidden);
  return out2;
}
function __driver_display_none_chain(el) {
  // Rendered text is empty when the element or any ancestor
  // (crossing shadow boundaries via the host) is display:none,
  // and for elements that never render (script/style/head/...).
  var node = el;
  while (node && node.nodeType === 1) {
    var tag = (node.localName || '').toLowerCase();
    if (node === el &&
        ['script', 'style', 'head', 'title', 'meta', 'link',
         'base', 'template', 'noscript'].indexOf(tag) !== -1)
      return true;
    try {
      if (getComputedStyle(node).display === 'none') return true;
    } catch (e) {}
    if (node.parentElement) node = node.parentElement;
    else {
      var root = node.getRootNode ? node.getRootNode() : null;
      node = (root && root.host) ? root.host : null;
    }
  }
  return false;
}
function __driver_has_shadow(el) {
  if (el.shadowRoot) return true;
  var all = el.querySelectorAll ? el.querySelectorAll('*') : [];
  for (var i = 0; i < all.length; i++)
    if (all[i].shadowRoot) return true;
  return false;
}
function __driver_rendered_text(el) {
  var t;
  try {
    var doc = el.ownerDocument;
    if (doc && (doc.contentType === 'text/xml' ||
                doc.contentType === 'application/xml')) {
      return String(el.textContent || '').trim();
    }
  } catch (e) {}
  // The engine's innerText excludes hidden descendants but not
  // a hidden root/ancestor: rendered text of a non-rendered
  // element is "" (W3C get element text), never its textContent.
  if (__driver_display_none_chain(el)) return '';
  var visibility = '';
  try { visibility = getComputedStyle(el).visibility || ''; }
  catch (e) {}
  if (visibility === 'hidden' || visibility === 'collapse')
    // Only descendants that override back to visible render.
    t = __driver_shadow_text(el, true);
  else if (__driver_has_shadow(el))
    t = __driver_shadow_text(el, false);
  else
    t = (el.innerText !== undefined && el.innerText !== null)
      ? el.innerText : (el.textContent || '');
  t = String(t).replace(/\s+/g, ' ').trim();
  var transform = '';
  try { transform = getComputedStyle(el).textTransform || ''; }
  catch (e) {}
  if (transform === 'uppercase') t = t.toUpperCase();
  else if (transform === 'lowercase') t = t.toLowerCase();
  else if (transform === 'capitalize')
    t = t.replace(/(^|[\s-])(\S)/g, function(m, sep, ch) {
      return sep + ch.toUpperCase();
    });
  return t;
}
"#;

fn driver_serializer_js(handle: &str) -> String {
    DRIVER_SERIALIZER_JS.replace(
        "__DRIVER_HANDLE__",
        &serde_json::to_string(handle).unwrap(),
    )
}

/// Wrap a classic execute/sync script body: deserialize
/// window/frame arguments, run the body with the client's
/// arguments, serialize the result; a returned promise is
/// awaited by the driver polling the sentinel token.
fn wrap_execute_sync(
    script: &str,
    handle: &str,
    token: &str,
    async_body: bool,
) -> String {
    let token_js = serde_json::to_string(token).unwrap();
    // Argument deserialization and result serialization are
    // driver code and run with pristine intrinsics swapped in;
    // the client's script runs with the page's own built-ins
    // (the engine swapped those in around this whole body).
    format!(
        "{}\n\
         var __args = [];\n\
         __driver_swap(true);\n\
         __driver_restore_json();\n\
         try {{\n\
           for (var __i = 0; __i < arguments.length; __i++)\n\
             __args.push(__driver_deserialize(arguments[__i]));\n\
           __driver_swap(false);\n\
           var __r;\n\
           try {{\n\
             __r = ({}function() {{\n{script}\n}}).apply(null, __args);\n\
           }} finally {{ __driver_swap(true); }}\n\
           __driver_restore_json();\n\
           if (__r && typeof __r.then === 'function')\n\
             return {{__rapidon_driver_json: __driver_encode(\n\
               __driver_await_value(__r, {token_js}))}};\n\
           return {{__rapidon_driver_json:\n\
             __driver_encode(__driver_serialize(__r))}};\n\
         }} catch (__e) {{\n\
           __driver_swap(true);\n\
           if (__e && __e.__driver_error_name)\n\
             return {{__rapidon_driver_json: __driver_encode(\n\
               {{__rapidon_driver_error: __driver_error_payload(__e)}})}};\n\
           throw __e;\n\
         }}",
        driver_serializer_js(handle),
        if async_body { "async " } else { "" },
    )
}

/// Wrap a classic execute/async script body: the callback
/// serializes its value (awaiting a promise value first), the
/// body itself runs as an async function so top-level await
/// works and a rejection becomes a javascript error.
fn wrap_execute_async(script: &str, handle: &str) -> String {
    format!(
        "{}\n\
         var __cb = arguments[arguments.length - 1];\n\
         var __called = false;\n\
         var __finish = function(__v) {{\n\
           if (__called) return;\n\
           __called = true;\n\
           __driver_swap(true);\n\
           __driver_restore_json();\n\
           if (__v && typeof __v.then === 'function') {{\n\
             Promise.resolve(__v).then(function(__val) {{\n\
               try {{ __cb({{__rapidon_driver_json: __driver_encode(__driver_serialize(__val))}}); }}\n\
               catch (__e) {{\n\
                 __cb({{__rapidon_driver_json: __driver_encode({{__rapidon_driver_error: __driver_error_payload(__e)}})}});\n\
               }}\n\
             }}, function(__err) {{\n\
               __cb({{__rapidon_driver_json: __driver_encode({{__rapidon_driver_error: {{error: 'javascript error',\n\
                 message: String((__err && __err.stack) || __err)}}}})}});\n\
             }});\n\
           }} else {{\n\
             try {{ __cb({{__rapidon_driver_json: __driver_encode(__driver_serialize(__v))}}); }}\n\
             catch (__e) {{\n\
               __cb({{__rapidon_driver_json: __driver_encode({{__rapidon_driver_error: __driver_error_payload(__e)}})}});\n\
             }}\n\
           }}\n\
         }};\n\
         var __args = [];\n\
         __driver_swap(true);\n\
         try {{\n\
           for (var __i = 0; __i < arguments.length - 1; __i++)\n\
             __args.push(__driver_deserialize(arguments[__i]));\n\
         }} catch (__e) {{\n\
           __finish({{__rapidon_driver_error: __driver_error_payload(__e)}});\n\
           return null;\n\
         }}\n\
         __args.push(__finish);\n\
         __driver_restore_json();\n\
         __driver_swap(false);\n\
         var __p;\n\
         try {{\n\
           __p = (async function() {{\n{script}\n}}).apply(null, __args);\n\
         }} catch (__e) {{\n\
           __driver_swap(true);\n\
           __finish({{__rapidon_driver_error: __driver_error_payload(__e)}});\n\
           return null;\n\
         }} finally {{ __driver_swap(true); }}\n\
         if (__p && typeof __p.then === 'function') {{\n\
           __p.then(null, function(__err) {{\n\
             if (__called) return;\n\
             __called = true;\n\
             __cb({{__rapidon_driver_json: __driver_encode({{__rapidon_driver_error: {{error: 'javascript error',\n\
               message: String((__err && __err.stack) || __err)}}}})}});\n\
           }});\n\
         }}\n\
         return null;",
        driver_serializer_js(handle),
    )
}

fn parse_frame_target(body: &Value) -> Result<FrameTarget, WdError> {
    // The parameters must be an object with an "id" that is
    // null (top-level), an integer index in [0, 65535], or an
    // element reference (W3C WebDriver "Switch to Frame": if id
    // is not null, a Number, or an Object representing a web
    // element, the error is invalid argument). A frame name/id
    // string is therefore invalid argument at the protocol
    // layer; the RAPIDON SDK resolves names client-side and
    // sends the element reference. Anything else (missing id,
    // bool, array, shadow reference, out-of-range index) is
    // invalid argument too.
    let Some(map) = body.as_object() else {
        return Err(invalid("switch to frame parameters must be an object"));
    };
    let Some(id) = map.get("id") else {
        return Err(invalid("switch to frame requires an \"id\""));
    };
    match id {
        Value::Null => Ok(FrameTarget::Top),
        Value::Number(_) => {
            let index = json_integer(id)
                .filter(|n| (0..=65535).contains(n))
                .ok_or_else(|| {
                    invalid("frame index must be an integer in [0, 65535]")
                })?;
            Ok(FrameTarget::Index(index))
        }
        Value::Object(map) => {
            if let Some(frame_ref) =
                map.get(FRAME_KEY).and_then(|v| v.as_str())
            {
                let (_, context_id) =
                    parse_child_context_id(frame_ref).ok_or_else(|| {
                        invalid("unknown frame reference")
                    })?;
                return Ok(FrameTarget::Context(context_id));
            }
            let element = map
                .get(ELEMENT_KEY)
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    invalid("frame id object must be an element reference")
                })?;
            Ok(FrameTarget::Element(element.to_string()))
        }
        _ => Err(invalid(
            "frame id must be null, a number, or an element reference",
        )),
    }
}
fn parse_print_options(body: &Value) -> Result<PrintOptions, WdError> {
    // Strict W3C print parameters: a present field with the
    // wrong type or an out-of-range value is invalid argument,
    // never silently defaulted.
    let Some(body) = body.as_object() else {
        return Err(invalid("print parameters must be an object"));
    };
    let mut options = PrintOptions::default();
    if let Some(orientation) = body.get("orientation") {
        match orientation.as_str() {
            Some("portrait") => options.landscape = false,
            Some("landscape") => options.landscape = true,
            _ => {
                return Err(invalid(
                    "print orientation must be \"portrait\" or \"landscape\"",
                ))
            }
        }
    }
    if let Some(scale) = body.get("scale") {
        match json_number(scale) {
            Some(scale) if (0.1..=2.0).contains(&scale) => {
                options.scale = scale as f32;
            }
            _ => return Err(invalid("print scale must be a number in [0.1, 2]")),
        }
    }
    for (key, slot) in [
        ("background", &mut options.background),
        ("shrinkToFit", &mut options.shrink_to_fit),
        ("displayHeaderFooter", &mut options.display_header_footer),
    ] {
        if let Some(value) = body.get(key) {
            match value.as_bool() {
                Some(value) => *slot = value,
                None => return Err(invalid(format!("print {key} must be a boolean"))),
            }
        }
    }
    for (key, slot) in [
        ("headerTemplate", &mut options.header_template),
        ("footerTemplate", &mut options.footer_template),
    ] {
        if let Some(template) = body.get(key) {
            match template.as_str() {
                Some(text) if !text.is_empty() => {
                    *slot = Some(text.to_string());
                    options.display_header_footer = true;
                }
                Some(_) => {}
                None => {
                    return Err(invalid(format!("print {key} must be a string")))
                }
            }
        }
    }
    if let Some(page) = body.get("page") {
        let Some(page) = page.as_object() else {
            return Err(invalid("print page must be an object"));
        };
        for (key, slot) in [
            ("width", &mut options.page_width_cm),
            ("height", &mut options.page_height_cm),
        ] {
            if let Some(value) = page.get(key) {
                match json_number(value) {
                    Some(value) if value > 0.0 => *slot = value as f32,
                    _ => {
                        return Err(invalid(format!(
                            "print page {key} must be a positive number (centimetres)"
                        )))
                    }
                }
            }
        }
    }
    if let Some(margin) = body.get("margin") {
        let Some(margin) = margin.as_object() else {
            return Err(invalid("print margin must be an object"));
        };
        for (key, slot) in [
            ("top", &mut options.margin_top_cm),
            ("bottom", &mut options.margin_bottom_cm),
            ("left", &mut options.margin_left_cm),
            ("right", &mut options.margin_right_cm),
        ] {
            if let Some(value) = margin.get(key) {
                match json_number(value) {
                    Some(value) if value >= 0.0 => *slot = value as f32,
                    _ => {
                        return Err(invalid(format!(
                            "print margin {key} must be a non-negative number (centimetres)"
                        )))
                    }
                }
            }
        }
    }
    if let Some(ranges) = body.get("pageRanges") {
        let Some(ranges) = ranges.as_array() else {
            return Err(invalid("print pageRanges must be an array"));
        };
        for range in ranges {
            let text = match range {
                Value::String(s) => s.clone(),
                Value::Number(_) => match json_integer(range) {
                    Some(n) if n >= 1 => n.to_string(),
                    _ => {
                        return Err(invalid(
                            "pageRanges entries must be positive page numbers or ranges",
                        ))
                    }
                },
                _ => {
                    return Err(invalid(
                        "pageRanges entries must be strings like \"1-3\" or \"2\"",
                    ))
                }
            };
            let parse_part = |part: &str| -> Result<Option<usize>, WdError> {
                if part.is_empty() {
                    return Ok(None);
                }
                if !part.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid(format!("invalid page range {text:?}")));
                }
                match part.parse::<usize>() {
                    Ok(n) if n >= 1 => Ok(Some(n)),
                    _ => Err(invalid(format!("invalid page range {text:?}"))),
                }
            };
            let (start, end) = match text.split_once('-') {
                Some((a, b)) => {
                    if b.contains('-') {
                        return Err(invalid(format!("invalid page range {text:?}")));
                    }
                    (parse_part(a)?, parse_part(b)?)
                }
                None => {
                    let page = parse_part(&text)?;
                    (page, page)
                }
            };
            if start.is_none() && end.is_none() {
                return Err(invalid(format!("invalid page range {text:?}")));
            }
            if let (Some(start), Some(end)) = (start, end) {
                if start > end {
                    return Err(invalid(format!(
                        "invalid page range {text:?}: start after end"
                    )));
                }
            }
            options.page_ranges.push((start, end));
        }
    }
    Ok(options)
}
/// Extract the first file from a zip archive (the shape Selenium's
/// LocalFileDetector sends to `POST /session/{id}/file`: one file,
/// stored or deflated). Returns (file name, bytes).
fn unzip_first_file(zip: &[u8]) -> Result<(String, Vec<u8>), WdError> {
    let invalid = |why: &str| {
        WdError::invalid_argument(format!("uploaded file is not a valid zip: {why}"))
    };
    // Local file header: PK\x03\x04, then fixed fields; name and
    // extra lengths at offsets 26/28, method at 8, sizes at 18/22
    // (may be zero when a data descriptor follows, so prefer the
    // central directory when present).
    if zip.len() < 30 || &zip[0..4] != b"PK\x03\x04" {
        return Err(invalid("missing local file header"));
    }
    let read_u16 = |at: usize| -> u16 {
        u16::from_le_bytes([zip[at], zip[at + 1]])
    };
    let read_u32 = |at: usize| -> u32 {
        u32::from_le_bytes([zip[at], zip[at + 1], zip[at + 2], zip[at + 3]])
    };
    let method = read_u16(8);
    let mut compressed_size = read_u32(18) as usize;
    let name_len = read_u16(26) as usize;
    let extra_len = read_u16(28) as usize;
    if 30 + name_len + extra_len > zip.len() {
        return Err(invalid("truncated local file header"));
    }
    let name = String::from_utf8_lossy(&zip[30..30 + name_len]).into_owned();
    let data_start = 30 + name_len + extra_len;
    if compressed_size == 0 {
        // Find the central directory entry for the real size.
        let mut found = None;
        let mut i = data_start;
        while i + 46 <= zip.len() {
            if &zip[i..i + 4] == b"PK\x01\x02" {
                found = Some(read_u32(i + 20) as usize);
                break;
            }
            i += 1;
        }
        compressed_size = found.ok_or_else(|| invalid("missing central directory"))?;
    }
    if data_start + compressed_size > zip.len() {
        return Err(invalid("truncated file data"));
    }
    let compressed = &zip[data_start..data_start + compressed_size];
    let bytes = match method {
        0 => compressed.to_vec(),
        8 => {
            use std::io::Read as _;
            let mut decoder = flate2::read::DeflateDecoder::new(compressed);
            let mut out = Vec::new();
            decoder
                .by_ref()
                .take((MAX_BODY_BYTES + 1) as u64)
                .read_to_end(&mut out)
                .map_err(|e| invalid(&format!("deflate failed: {e}")))?;
            if out.len() > MAX_BODY_BYTES {
                return Err(invalid("uncompressed file exceeds size limit"));
            }
            out
        }
        other => {
            return Err(invalid(&format!(
                "unsupported zip compression method {other}"
            )))
        }
    };
    Ok((name, bytes))
}

// ---------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------

struct SessionSettings {
    engine: EngineConfig,
    timeouts: Timeouts,
    wait_strategy: WaitStrategy,
    page_load_strategy: String,
    capture_enabled: bool,
    proxy_description: Value,
    ignored_chrome_args: Vec<String>,
    ignored_chrome_options: Vec<String>,
    strict_file_interactability: bool,
    download_dir: Option<String>,
    bidi_requested: bool,
    cdp_browser_context: bool,
    /// Exact `unhandledPromptBehavior` capability echo: the
    /// string form, or the object form as given (W3C returns
    /// the object, not a flattened string).
    prompt_behavior_echo: Value,
    /// Per-prompt-type handlers (alert/confirm/prompt/
    /// beforeUnload/default) for the classic prompt handling
    /// in session_command.
    prompt_handlers: HashMap<String, String>,
}

/// Validate one capability set's shape: known capability names
/// (extension capabilities must contain a ":"), value types and
/// enum ranges. Shape failures are 400 invalid argument, checked
/// for alwaysMatch and every firstMatch entry before matching;
/// whether a well-shaped set can be honoured (browserName,
/// platformName, proxy type, prompt behaviour) is matching and
/// stays session-not-created in parse_capabilities.
fn validate_capability_set(caps: &serde_json::Map<String, Value>) -> Result<(), WdError> {
    const PROMPT_HANDLERS: [&str; 5] = [
        "dismiss",
        "accept",
        "dismiss and notify",
        "accept and notify",
        "ignore",
    ];
    for (key, value) in caps {
        match key.as_str() {
            "browserName" | "browserVersion" | "platformName" => {
                if !value.is_null() && !value.is_string() {
                    return Err(invalid(format!("capability {key} must be a string")));
                }
            }
            "acceptInsecureCerts" | "strictFileInteractability" | "webSocketUrl"
            | "setWindowRect" => {
                if !value.is_null() && !value.is_boolean() {
                    return Err(invalid(format!("capability {key} must be a boolean")));
                }
            }
            "pageLoadStrategy" => match value.as_str() {
                Some("normal" | "eager" | "none") => {}
                _ if value.is_null() => {}
                _ => {
                    return Err(invalid(
                        "capability pageLoadStrategy must be \"normal\", \"eager\" or \"none\"",
                    ))
                }
            },
            "timeouts" => {
                if !value.is_null() {
                    // Reuse the endpoint validation on a scratch
                    // copy: strict unknown keys in capabilities.
                    Timeouts::default().apply(value, true)?;
                }
            }
            "proxy" => validate_proxy_capability(value)?,
            "unhandledPromptBehavior" => match value {
                Value::String(handler) if PROMPT_HANDLERS.contains(&handler.as_str()) => {}
                Value::Object(map) => {
                    for (prompt, handler) in map {
                        if !matches!(
                            prompt.as_str(),
                            "alert" | "beforeUnload" | "confirm" | "default" | "prompt"
                        ) || !handler
                            .as_str()
                            .map(|h| PROMPT_HANDLERS.contains(&h))
                            .unwrap_or(false)
                        {
                            return Err(invalid(
                                "capability unhandledPromptBehavior object must map \
                                 alert/beforeUnload/confirm/default/prompt to a prompt handler",
                            ));
                        }
                    }
                }
                _ => {
                    return Err(invalid(
                        "capability unhandledPromptBehavior must be a prompt handler \
                         string or an object of prompt handlers",
                    ))
                }
            },
            "userPromptHandler" => match value {
                Value::Null => {}
                Value::String(handler) if PROMPT_HANDLERS.contains(&handler.as_str()) => {}
                Value::Object(map) => {
                    for (prompt, handler) in map {
                        if !matches!(
                            prompt.as_str(),
                            "alert" | "beforeUnload" | "confirm" | "default" | "prompt"
                        ) || !handler
                            .as_str()
                            .map(|h| PROMPT_HANDLERS.contains(&h))
                            .unwrap_or(false)
                        {
                            return Err(invalid(
                                "capability userPromptHandler object must map \
                                 alert/beforeUnload/confirm/default/prompt to a prompt handler",
                            ));
                        }
                    }
                }
                _ => {
                    return Err(invalid(
                        "capability userPromptHandler must be a prompt handler string \
                         or an object of prompt handlers",
                    ))
                }
            },
            _ if key.contains(':') => {}
            _ => {
                return Err(invalid(format!(
                    "unrecognised capability {key:?}: extension capabilities must \
                     contain a \":\""
                )))
            }
        }
    }
    Ok(())
}

fn validate_proxy_capability(value: &Value) -> Result<(), WdError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(proxy) = value.as_object() else {
        return Err(invalid("capability proxy must be an object"));
    };
    match proxy.get("proxyType").and_then(|v| v.as_str()) {
        Some("pac" | "direct" | "autodetect" | "system" | "manual") => {}
        _ => {
            return Err(invalid(
                "capability proxy.proxyType must be \"pac\", \"direct\", \
                 \"autodetect\", \"system\" or \"manual\"",
            ))
        }
    }
    for field in [
        "proxyAutoconfigUrl",
        "ftpProxy",
        "httpProxy",
        "sslProxy",
        "socksProxy",
        "socksUsername",
        "socksPassword",
    ] {
        if let Some(item) = proxy.get(field) {
            if !item.is_string() {
                return Err(invalid(format!("capability proxy.{field} must be a string")));
            }
        }
    }
    if let Some(version) = proxy.get("socksVersion") {
        match json_integer(version) {
            Some(n) if (0..=255).contains(&n) => {}
            _ => {
                return Err(invalid(
                    "capability proxy.socksVersion must be an integer in [0, 255]",
                ))
            }
        }
    }
    if let Some(no_proxy) = proxy.get("noProxy") {
        let Some(entries) = no_proxy.as_array() else {
            return Err(invalid("capability proxy.noProxy must be an array of strings"));
        };
        if entries.iter().any(|entry| !entry.is_string()) {
            return Err(invalid("capability proxy.noProxy must be an array of strings"));
        }
    }
    Ok(())
}

/// W3C "processing capabilities": the parameters must carry a
/// capabilities object; alwaysMatch/firstMatch shapes and every
/// capability set are validated (400 invalid argument), merging
/// a key present in both alwaysMatch and a firstMatch entry is
/// invalid argument, and the merged sets are returned in order
/// for matching. Legacy desiredCapabilities (documented RAPIDON
/// extension for Selenium 3/Grid clients) is still honoured
/// when no capabilities object is present.
fn capability_candidates(body: &Value) -> Result<Vec<Value>, WdError> {
    let Some(body) = body.as_object() else {
        return Err(invalid("new session parameters must be an object"));
    };
    let Some(capabilities) = body.get("capabilities") else {
        if let Some(desired) = body.get("desiredCapabilities") {
            let Some(desired) = desired.as_object() else {
                return Err(invalid("desiredCapabilities must be an object"));
            };
            validate_capability_set(desired)?;
            return Ok(vec![Value::Object(desired.clone())]);
        }
        return Err(invalid(
            "new session parameters must contain a \"capabilities\" object",
        ));
    };
    let Some(capabilities) = capabilities.as_object() else {
        return Err(invalid("capabilities must be an object"));
    };
    let always = match capabilities.get("alwaysMatch") {
        None => serde_json::Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(invalid("capabilities.alwaysMatch must be an object")),
    };
    validate_capability_set(&always)?;
    let firsts: Vec<serde_json::Map<String, Value>> =
        match capabilities.get("firstMatch") {
            None => vec![serde_json::Map::new()],
            Some(Value::Array(entries)) if !entries.is_empty() => {
                let mut firsts = Vec::new();
                for entry in entries {
                    let Some(entry) = entry.as_object() else {
                        return Err(invalid(
                            "capabilities.firstMatch entries must be objects",
                        ));
                    };
                    firsts.push(entry.clone());
                }
                firsts
            }
            Some(_) => {
                return Err(invalid(
                    "capabilities.firstMatch must be a non-empty array of objects",
                ))
            }
        };
    let mut candidates = Vec::new();
    for first in &firsts {
        validate_capability_set(first)?;
        let mut merged = always.clone();
        for (key, value) in first {
            if merged.contains_key(key) {
                return Err(invalid(format!(
                    "capability {key:?} is present in both alwaysMatch and firstMatch"
                )));
            }
            merged.insert(key.clone(), value.clone());
        }
        candidates.push(Value::Object(merged));
    }
    Ok(candidates)
}
fn parse_capabilities(
    caps: &Value,
    driver: &DriverConfig,
) -> Result<SessionSettings, WdError> {
    let get = |key: &str| caps.get(key);
    let mut engine = EngineConfig {
        proxy: driver.proxy.clone(),
        user_agent: driver.user_agent.clone(),
        allow_private_network: driver.allow_private_network,
        // Resolved after rapidon:options below: operator
        // --allow-file-access, or the session's final
        // allowPrivateNetwork state (local-testing opt-in).
        allow_file_access: driver.allow_file_access,
        capture_network: true,
        ..EngineConfig::default()
    };
    let mut timeouts = Timeouts::default();
    let mut wait_strategy = WaitStrategy::Load;
    let mut page_load_strategy = "normal".to_string();
    let mut ignored_chrome_args: Vec<String> = Vec::new();
    // Explicit rapidon:options allowFileAccess request, if any;
    // resolved against the operator flags at the end.
    let mut file_access_request: Option<bool> = None;
    let mut ignored_chrome_options: Vec<String> = Vec::new();
    let mut prefs_download_dir: Option<String> = None;

    // browserName: "rapidon"/"obscura"/absent are native. "chrome" and
    // "chromium" are accepted as routing aliases so a stock Selenium
    // Remote client (ChromeOptions) can connect; the response always
    // identifies the browser as rapidon. Anything else is rejected.
    if let Some(name) = get("browserName").and_then(|v| v.as_str()) {
        match name.to_lowercase().as_str() {
            "" | "rapidon" | "obscura" | "chrome" | "chromium" => {}
            other => {
                return Err(WdError::session_not_created(format!(
                    "browserName {other:?} not supported; this driver is rapidon \
                     (accepts rapidon/obscura, and chrome/chromium as Selenium \
                     routing aliases)"
                )))
            }
        }
    }
    // browserVersion: the driver version, or a Chrome identity
    // profile major (E2, e.g. "145" / "145.0.0.0") applied to
    // UA + Client Hints. Anything else is rejected honestly.
    if let Some(version) = get("browserVersion").and_then(|v| v.as_str()) {
        if !version.is_empty() && version != VERSION {
            let head = version.split('.').next().unwrap_or("");
            match head.parse::<u32>() {
                Ok(major) if (80..=999).contains(&major) => {
                    engine.browser_version = Some(version.to_string());
                }
                _ => {
                    return Err(WdError::session_not_created(format!(
                        "browserVersion {version:?} not available;                          rapidon-driver is {VERSION} (or pass a Chrome                          identity major like \"145\")"
                    )))
                }
            }
        }
    }
    if let Some(platform) = get("platformName").and_then(|v| v.as_str()) {
        // Capability matching is exact: "LINUX" does not match
        // the "linux" platform (W3C matching is case-sensitive,
        // so a firstMatch entry asking for it is skipped).
        if !matches!(platform, "" | "any")
            && platform != host_platform_name()
        {
            return Err(WdError::session_not_created(format!(
                "platformName {platform:?} not available; driver runs on {}",
                host_platform_name()
            )));
        }
    }
    if let Some(accept) = get("acceptInsecureCerts").and_then(|v| v.as_bool()) {
        engine.accept_insecure_certs = accept;
    }
    if let Some(strategy) = get("pageLoadStrategy").and_then(|v| v.as_str()) {
        match strategy {
            "normal" => wait_strategy = WaitStrategy::Load,
            "eager" => wait_strategy = WaitStrategy::DomContentLoaded,
            // Real commit-point return (C22), not an approximation.
            "none" => wait_strategy = WaitStrategy::None,
            other => {
                return Err(WdError::session_not_created(format!(
                    "pageLoadStrategy {other:?} not supported"
                )))
            }
        }
        page_load_strategy = strategy.to_string();
    }
    if let Some(t) = get("timeouts").filter(|t| !t.is_null()) {
        // Shape was already validated as invalid argument in
        // validate_capability_set; this applies the values.
        timeouts.apply(t, true)?;
    }
    // All five W3C handler values, string or per-type object
    // form; applied at the next command while a prompt is open
    // (see session_command). Shape was validated as invalid
    // argument in validate_capability_set. The engine keeps
    // the effective default for its own dialog paths; the
    // per-type map lives in the driver (SharedSession).
    let mut prompt_behavior_echo = json!("dismiss and notify");
    let mut prompt_handlers: HashMap<String, String> = HashMap::new();
    match get("unhandledPromptBehavior") {
        Some(Value::String(behavior)) => {
            engine.unhandled_prompt_behavior = behavior.clone();
            prompt_handlers
                .insert("default".to_string(), behavior.clone());
            prompt_behavior_echo = json!(behavior);
        }
        Some(Value::Object(map)) => {
            for (prompt, handler) in map {
                if let Some(handler) = handler.as_str() {
                    prompt_handlers
                        .insert(prompt.clone(), handler.to_string());
                }
            }
            if let Some(default) = prompt_handlers.get("default") {
                engine.unhandled_prompt_behavior = default.clone();
            }
            prompt_behavior_echo = Value::Object(map.clone());
        }
        _ => {}
    }
    // BiDi userPromptHandler maps onto the same modal-dialog
    // behaviour (dialogs freeze page JS in the engine, round 5),
    // except accept/dismiss auto-handle the prompt the moment it
    // opens (BiDi semantics) instead of at the next classic
    // command, and ignore leaves it for handleUserPrompt.
    let mut user_prompt_beforeunload: Option<String> = None;
    if let Some(handler) = get("userPromptHandler") {
        if !handler.is_null() {
            let behavior = match handler {
                Value::String(s) => Some(s.clone()),
                Value::Object(map) => {
                    user_prompt_beforeunload = map
                        .get("beforeUnload")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    ["alert", "confirm", "prompt", "beforeUnload"]
                        .iter()
                        .filter_map(|k| map.get(*k).and_then(|v| v.as_str()))
                        .next()
                        .map(|s| s.to_string())
                }
                _ => None,
            };
            match behavior.as_deref() {
                Some("accept") => {
                    engine.unhandled_prompt_behavior = "accept".to_string();
                    engine.prompt_auto_handle = true;
                }
                Some("dismiss") => {
                    engine.unhandled_prompt_behavior = "dismiss".to_string();
                    engine.prompt_auto_handle = true;
                }
                Some("accept and notify") => {
                    engine.unhandled_prompt_behavior =
                        "accept and notify".to_string();
                }
                Some("dismiss and notify") => {
                    engine.unhandled_prompt_behavior =
                        "dismiss and notify".to_string();
                }
                Some("ignore") => {
                    engine.unhandled_prompt_behavior = "ignore".to_string();
                }
                _ => {
                    return Err(WdError::session_not_created(format!(
                        "userPromptHandler {handler} not supported"
                    )))
                }
            }
        }
    }
    let strict_file_interactability =
        get("strictFileInteractability").and_then(|v| v.as_bool()).unwrap_or(false);
    // WebDriver BiDi: webSocketUrl=true is honoured with a real
    // BiDi endpoint (see bidi.rs); the URL is returned in the
    // session capabilities.
    let mut bidi_requested =
        get("webSocketUrl").and_then(|v| v.as_bool()) == Some(true);
    let mut cdp_browser_context = false;

    // W3C proxy capability. No silent fallback: unsupported proxy
    // types fail session creation instead of browsing direct.
    let mut proxy_from_caps: Option<Option<String>> = None;
    if let Some(proxy) = get("proxy").filter(|proxy| !proxy.is_null()) {
        let proxy_type = proxy
            .get("proxyType")
            .and_then(|v| v.as_str())
            .unwrap_or("manual");
        match proxy_type {
            "direct" => proxy_from_caps = Some(None),
            "manual" => {
                if proxy
                    .get("noProxy")
                    .and_then(|v| v.as_array())
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
                {
                    return Err(WdError::session_not_created(
                        "proxy.noProxy bypass lists cannot be honoured by the \
                         engine; refusing rather than proxying everything",
                    ));
                }
                if let Some(socks) = proxy.get("socksProxy").and_then(|v| v.as_str()) {
                    let version = proxy
                        .get("socksVersion")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(5);
                    proxy_from_caps = Some(Some(format!("socks{version}://{socks}")));
                } else if let Some(http) = proxy
                    .get("httpProxy")
                    .or_else(|| proxy.get("sslProxy"))
                    .and_then(|v| v.as_str())
                {
                    let url = if http.contains("://") {
                        http.to_string()
                    } else {
                        format!("http://{http}")
                    };
                    proxy_from_caps = Some(Some(url));
                } else {
                    return Err(WdError::session_not_created(
                        "proxyType manual without httpProxy/sslProxy/socksProxy",
                    ));
                }
            }
            other => {
                return Err(WdError::session_not_created(format!(
                    "proxyType {other:?} not supported (manual/direct only); \
                     refusing silent direct fallback"
                )))
            }
        }
    }
    let proxy_explicit_direct = matches!(proxy_from_caps, Some(None));
    if let Some(proxy) = proxy_from_caps {
        engine.proxy = proxy;
    }

    // goog:chromeOptions (round 7 task 7): honour what maps to
    // real engine settings, name everything else in
    // rapidon:ignoredChromeOptions (args keep their own
    // rapidon:ignoredChromeArgs list). Nothing is silently
    // dropped: malformed shapes fail session creation, a
    // non-empty extensions list is declared ignored (there is
    // no extension engine), prefs download.default_directory
    // is honoured as the session download directory, and
    // unhonoured prefs keys are named as prefs.<key>. Empty
    // values (stock Selenium always sends extensions: []) are
    // no-ops and are not noise-listed.
    if let Some(chrome_options) = get("goog:chromeOptions") {
        let Some(options) = chrome_options.as_object() else {
            return Err(WdError::session_not_created(
                "goog:chromeOptions must be an object",
            ));
        };
        let mut keys: Vec<&String> = options.keys().collect();
        keys.sort();
        for key in keys {
            let value = &options[key];
            match key.as_str() {
                "args" => {
                    let Some(args) = value.as_array() else {
                        return Err(WdError::session_not_created(
                            "goog:chromeOptions.args must be an array",
                        ));
                    };
                    for arg in args {
                        let Some(arg) = arg.as_str() else {
                            return Err(WdError::session_not_created(
                                "goog:chromeOptions.args must be strings",
                            ));
                        };
                        if let Some(ua) = arg.strip_prefix("--user-agent=") {
                            engine.user_agent = Some(ua.to_string());
                        } else if let Some(size) =
                            arg.strip_prefix("--window-size=")
                        {
                            let mut parts = size.split(',');
                            if let (Some(w), Some(h)) =
                                (parts.next(), parts.next())
                            {
                                if let (Ok(w), Ok(h)) =
                                    (w.parse::<f32>(), h.parse::<f32>())
                                {
                                    engine.viewport = (w, h);
                                }
                            }
                        } else if let Some(dir) =
                            arg.strip_prefix("--user-data-dir=")
                        {
                            engine.user_data_dir =
                                Some(std::path::PathBuf::from(dir));
                        } else if arg == "--ignore-certificate-errors" {
                            engine.accept_insecure_certs = true;
                        } else if let Some(rules) =
                            arg.strip_prefix("--host-resolver-rules=")
                        {
                            // Chrome's WPT runner maps *.test to
                            // loopback this way; honoured per
                            // session, SSRF deny-set still applies.
                            if rules.trim().is_empty() {
                                return Err(WdError::session_not_created(
                                    "goog:chromeOptions --host-resolver-rules must not be empty",
                                ));
                            }
                            engine.host_resolver_rules =
                                Some(rules.to_string());
                        } else if arg == "--headless"
                            || arg.starts_with("--headless=")
                        {
                            // Always headless; nothing to do.
                        } else {
                            ignored_chrome_args.push(arg.to_string());
                        }
                    }
                }
                "extensions" => {
                    let Some(extensions) = value.as_array() else {
                        return Err(WdError::session_not_created(
                            "goog:chromeOptions.extensions must be an array",
                        ));
                    };
                    if !extensions.is_empty() {
                        ignored_chrome_options.push("extensions".to_string());
                    }
                }
                "prefs" => {
                    let Some(prefs) = value.as_object() else {
                        return Err(WdError::session_not_created(
                            "goog:chromeOptions.prefs must be an object",
                        ));
                    };
                    let mut pref_keys: Vec<&String> = prefs.keys().collect();
                    pref_keys.sort();
                    for pref_key in pref_keys {
                        let pref_value = &prefs[pref_key];
                        match pref_key.as_str() {
                            "download.default_directory" => {
                                match pref_value.as_str() {
                                    Some(dir) if !dir.is_empty() => {
                                        prefs_download_dir =
                                            Some(dir.to_string());
                                    }
                                    _ => {
                                        return Err(
                                            WdError::session_not_created(
                                                "goog:chromeOptions.prefs \
                                                 download.default_directory \
                                                 must be a non-empty string",
                                            ),
                                        )
                                    }
                                }
                            }
                            // The engine never prompts for a
                            // download, so false is honoured and
                            // true (prompt me) cannot be.
                            "download.prompt_for_download" => {
                                match pref_value.as_bool() {
                                    Some(false) => {}
                                    Some(true) => ignored_chrome_options
                                        .push(format!("prefs.{pref_key}")),
                                    None => {
                                        return Err(
                                            WdError::session_not_created(
                                                "goog:chromeOptions.prefs \
                                                 download.prompt_for_download \
                                                 must be a boolean",
                                            ),
                                        )
                                    }
                                }
                            }
                            _ => ignored_chrome_options
                                .push(format!("prefs.{pref_key}")),
                        }
                    }
                }
                // detach=false matches the real behaviour (the
                // session owns the engine); detach=true and
                // every other non-empty option (binary,
                // debuggerAddress, excludeSwitches, ...) is
                // declared ignored, never silently dropped.
                "detach" if value.as_bool() == Some(false) => {}
                _ => {
                    let empty = value.is_null()
                        || value.as_array().map(|a| a.is_empty()) == Some(true)
                        || value.as_object().map(|o| o.is_empty())
                            == Some(true)
                        || value.as_str().map(|s| s.is_empty()) == Some(true);
                    if !empty {
                        ignored_chrome_options.push(key.clone());
                    }
                }
            }
        }
    }

    // rapidon:options (vendor capability from the Python SDK).
    if let Some(options) = get("rapidon:options") {
        if options.get("headless").and_then(|v| v.as_bool()) == Some(false) {
            return Err(WdError::session_not_created(
                "headless=false cannot be honoured: RAPIDON is a headless engine",
            ));
        }
        if let Some(capture) = options.get("captureNetwork").and_then(|v| v.as_bool()) {
            engine.capture_network = capture;
        }
        if options.get("bidi").and_then(|v| v.as_bool()) == Some(true) {
            bidi_requested = true;
        }
        if options
            .get("cdpBrowserContext")
            .and_then(|v| v.as_bool())
            == Some(true)
        {
            cdp_browser_context = true;
        }
        if let Some(proxy) = options.get("proxy").and_then(|v| v.as_str()) {
            engine.proxy = Some(proxy.to_string());
        }
        if let Some(ua) = options.get("userAgent").and_then(|v| v.as_str()) {
            engine.user_agent = Some(ua.to_string());
        }
        if let Some(allow) = options
            .get("allowPrivateNetwork")
            .and_then(|v| v.as_bool())
        {
            if allow && !driver.allow_private_network {
                return Err(WdError::session_not_created(
                    "allowPrivateNetwork=true requires the driver to be started \
                     with --allow-private-network (operator opt-in)",
                ));
            }
            engine.allow_private_network = allow;
        }
        if let Some(allow) = options
            .get("allowFileAccess")
            .and_then(|v| v.as_bool())
        {
            // A session can never grant itself local-file read:
            // the operator must have opted in at driver start
            // (--allow-file-access, or --allow-private-network as
            // the local-testing opt-in). Opting out always works.
            if allow && !driver.allow_file_access
                && !driver.allow_private_network
            {
                return Err(WdError::session_not_created(
                    "allowFileAccess=true requires the driver to be started \
                     with --allow-file-access (or --allow-private-network) \
                     (operator opt-in)",
                ));
            }
            file_access_request = Some(allow);
        }
        if let Some(viewport) = options.get("viewport") {
            if let (Some(w), Some(h)) = (
                viewport.get("width").and_then(|v| v.as_f64()),
                viewport.get("height").and_then(|v| v.as_f64()),
            ) {
                engine.viewport = (w as f32, h as f32);
            }
        }
        if let Some(locale) = options.get("locale").and_then(|v| v.as_str()) {
            if !locale.is_empty() {
                rapidon_engine::validate_locale(locale)
                    .map_err(|e| WdError::session_not_created(e.to_string()))?;
                engine.locale = Some(locale.to_string());
            }
        }
        if let Some(timezone) = options.get("timezone").and_then(|v| v.as_str()) {
            if !timezone.is_empty() {
                rapidon_engine::validate_timezone(timezone)
                    .map_err(|e| WdError::session_not_created(e.to_string()))?;
                engine.timezone = Some(timezone.to_string());
            }
        }
    }
    if let Some(options) = get("rapidon:options") {
        if let Some(dir) = options
            .get("userDataDir")
            .or_else(|| options.get("user_data_dir"))
            .and_then(|v| v.as_str())
        {
            if dir.is_empty() {
                return Err(WdError::session_not_created(
                    "rapidon:options.userDataDir must not be empty",
                ));
            }
            engine.user_data_dir = Some(std::path::PathBuf::from(dir));
        }
        if let Some(version) = options
            .get("browserVersion")
            .and_then(|v| v.as_str())
        {
            engine.browser_version = Some(version.to_string());
        }
        if let Some(platform) = options.get("platform").and_then(|v| v.as_str()) {
            match platform.to_lowercase().as_str() {
                "windows" | "macos" | "linux" | "android" => {
                    engine.platform = Some(platform.to_lowercase());
                }
                other => {
                    return Err(WdError::session_not_created(format!(
                        "rapidon:options.platform {other:?} not supported                          (windows, macos, linux, android)"
                    )))
                }
            }
        }
        if let Some(screen) = options.get("screen") {
            if let (Some(w), Some(h)) = (
                screen.get("width").and_then(|v| v.as_f64()),
                screen.get("height").and_then(|v| v.as_f64()),
            ) {
                if w <= 0.0 || h <= 0.0 {
                    return Err(WdError::session_not_created(
                        "rapidon:options.screen width/height must be positive",
                    ));
                }
                engine.screen = Some((w as f32, h as f32));
            }
        }
        if let Some(accept) = options
            .get("acceptInsecureCerts")
            .and_then(|v| v.as_bool())
        {
            engine.accept_insecure_certs = accept;
        }
        if let Some(rules) = options.get("hostResolverRules") {
            match rules.as_str() {
                Some(rules) if !rules.trim().is_empty() => {
                    engine.host_resolver_rules = Some(rules.to_string());
                }
                _ => {
                    return Err(WdError::session_not_created(
                        "rapidon:options.hostResolverRules must be a non-empty string",
                    ));
                }
            }
        }
    }
    // Explicit rapidon:options downloadDir wins over the
    // honoured goog:chromeOptions prefs download directory.
    let download_dir = get("rapidon:options")
        .and_then(|options| {
            options
                .get("downloadDir")
                .or_else(|| options.get("downloadDirectory"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .or(prefs_download_dir);

    // file:// decision (round 7 task 4): an explicit session
    // request wins; otherwise file access follows the operator's
    // --allow-file-access, or the session's final private-network
    // state — so opting out of private network also drops the
    // file access that was only implied by it. The SSRF gate
    // itself is never touched by file access.
    engine.allow_file_access = match file_access_request {
        Some(allow) => allow,
        None => driver.allow_file_access || engine.allow_private_network,
    };

    // I4: never echo proxy credentials back. With no proxy
    // requested or configured, the capability default is the
    // empty object; "direct" is echoed only when the client
    // explicitly asked for it.
    let proxy_description = match &engine.proxy {
        Some(proxy) => json!({
            "proxyType": "manual",
            "rapidon:proxyUrl": redact_proxy_url(proxy),
        }),
        None if proxy_explicit_direct => json!({"proxyType": "direct"}),
        None => json!({}),
    };

    // beforeunload handler: classic WebDriver always
    // auto-accepts the prompt, whatever unhandledPromptBehavior
    // says. Only a BiDi session (webSocketUrl requested) honours
    // an explicit beforeUnload/default handler (accept /
    // dismiss / ignore; notify variants collapse to their base).
    if bidi_requested {
        let handler = user_prompt_beforeunload
            .clone()
            .or_else(|| prompt_handlers.get("beforeUnload").cloned())
            .or_else(|| prompt_handlers.get("default").cloned());
        if let Some(handler) = handler {
            engine.beforeunload_handler = handler
                .strip_suffix(" and notify")
                .unwrap_or(&handler)
                .to_string();
        }
    }

    Ok(SessionSettings {
        capture_enabled: engine.capture_network,
        engine,
        timeouts,
        wait_strategy,
        page_load_strategy,
        proxy_description,
        ignored_chrome_args,
        ignored_chrome_options,
        strict_file_interactability,
        download_dir,
        bidi_requested,
        cdp_browser_context,
        prompt_behavior_echo,
        prompt_handlers,
    })
}

// ---------------------------------------------------------------------
// Server state + routing
// ---------------------------------------------------------------------

struct Server {
    config: DriverConfig,
    sessions: Mutex<HashMap<String, tokio::sync::mpsc::Sender<Command>>>,
    counter: AtomicU64,
    /// Virtual-authenticator stores by session id. Shared with the
    /// session thread so the page polyfill bridge can be served
    /// directly by the HTTP layer — routing it through the session
    /// thread would deadlock against the execute_async call that is
    /// waiting for navigator.credentials.create/get to resolve.
    webauthn_stores:
        Mutex<HashMap<String, Arc<Mutex<Vec<webauthn::Authenticator>>>>>,
    shared_sessions: Mutex<HashMap<String, Arc<SharedSession>>>,
    /// Sessions created through CDP Target.createBrowserContext
    /// (round 5m): the non-default browser contexts
    /// Target.getBrowserContexts reports. Every session is an
    /// isolated context (own cookies/storage); sessions not in
    /// this set belong to the default context.
    cdp_browser_contexts: Mutex<HashSet<String>>,
}

impl Server {
    /// W3C readiness: ready unless active sessions reached the
    /// maximum this endpoint node serves concurrently.
    pub(crate) fn ready(&self) -> bool {
        self.sessions.lock().unwrap().len() < MAX_SESSIONS
    }

    fn new_session_id(&self) -> String {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // UUID-shaped, locally unique (pid + time + counter).
        format!(
            "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
            (nanos >> 64) as u32 ^ std::process::id(),
            (nanos >> 48) as u16,
            (nanos >> 32) as u16 & 0x0fff,
            0x8000 | ((nanos >> 16) as u16 & 0x3fff),
            ((nanos as u64) ^ (n << 16)) & 0xffff_ffff_ffff
        )
    }

    pub(crate) fn create_session(
        self: &Arc<Self>,
        body: &Value,
        host: Option<&str>,
    ) -> WdResult {
        if self.sessions.lock().unwrap().len() >= MAX_SESSIONS {
            return Err(WdError::session_not_created(format!(
                "maximum {MAX_SESSIONS} concurrent sessions"
            )));
        }
        // Round 7 task 10: a session the address space cannot hold
        // would make V8 abort the whole process (SIGTRAP) on first
        // JS use; refuse it explicitly instead. See address_space.
        if let Err(message) =
            address_space::check_new_session(self.sessions.lock().unwrap().len())
        {
            return Err(WdError::session_not_created(message));
        }
        let mut last_error: Option<WdError> = None;
        for caps in capability_candidates(body)? {
            match parse_capabilities(&caps, &self.config) {
                Ok(settings) => return self.spawn_session(settings, host),
                Err(e) => last_error = Some(e),
            }
        }
        Err(last_error
            .unwrap_or_else(|| WdError::session_not_created("no capability set matched")))
    }

    fn spawn_session(
        self: &Arc<Self>,
        settings: SessionSettings,
        host: Option<&str>,
    ) -> WdResult {
        // Locale/timezone sessions initialise JS eagerly during
        // spawn (ICU validation); under a too-small address space
        // that would abort the process, so refuse up front.
        if settings.engine.locale.is_some() || settings.engine.timezone.is_some() {
            if let Err(message) = address_space::check_js_init() {
                return Err(WdError::session_not_created(message));
            }
        }
        let request_host = host.map(|h| h.to_string());
        let session_id = self.new_session_id();
        let window_handle = format!("window-{session_id}");
        let (cmd_tx, mut cmd_rx) =
            tokio::sync::mpsc::channel::<Command>(SESSION_QUEUE);
        let (ready_tx, ready_rx) =
            mpsc::sync_channel::<Result<String, String>>(1);
        let server = self.clone();
        let thread_session_id = session_id.clone();
        let thread_window_handle = window_handle.clone();
        let capture_enabled = settings.capture_enabled;
        let cdp_browser_context = settings.cdp_browser_context;
        let strict_file_interactability = settings.strict_file_interactability;
        let download_dir_owned = settings.download_dir.is_none();
        let thread_download_dir = match settings.download_dir.clone() {
            Some(dir) => std::path::PathBuf::from(dir),
            // I5: fresh private dir, not a predictable path.
            None => secure_temp_dir("rapidon-downloads").unwrap_or_else(|_| {
                std::env::temp_dir().join(format!(
                    "rapidon-downloads-{}-{session_id}",
                    std::process::id()
                ))
            }),
        };
        let thread_download_dir_echo = thread_download_dir.clone();
        let timeouts = settings.timeouts.clone();
        let wait_strategy = settings.wait_strategy;
        let engine_config = settings.engine.clone();
        let authority = match &request_host {
            Some(host) if !host.is_empty() => host.clone(),
            _ => {
                let host = if self.config.host == "0.0.0.0" || self.config.host == "::" {
                    "127.0.0.1".to_string()
                } else {
                    self.config.host.clone()
                };
                format!("{host}:{}", self.config.port)
            }
        };
        let thread_driver_base = format!("http://{authority}");
        let webauthn_store: Arc<Mutex<Vec<webauthn::Authenticator>>> =
            Arc::new(Mutex::new(Vec::new()));
        let thread_webauthn_store = webauthn_store.clone();
        let shared = Arc::new(SharedSession::new());
        *shared.prompt_handlers.lock().unwrap() =
            settings.prompt_handlers.clone();
        *shared.current_context.lock().unwrap() = window_handle.clone();
        *shared.window_handles.lock().unwrap() = vec![window_handle.clone()];
        *shared.timeouts.lock().unwrap() = timeouts.clone();
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name(format!("rapidon-session-{session_id}"))
            // V8 bootstrap + deep page script stacks; virtual
            // reservation only, pages commit on use.
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                // Crash audit: a panic anywhere in session init or in
                // one command must not kill the driver or other
                // sessions. Init panics are reported immediately as
                // session-not-created (not a 30s ready timeout);
                // command panics end only this session (its state may
                // be inconsistent) with an explicit error reply, and
                // the cleanup below still runs.
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!(
                            "cannot build session runtime: {e}"
                        )));
                        return;
                    }
                };
                let init = match std::panic::catch_unwind(
                    std::panic::AssertUnwindSafe(|| {
                        runtime.block_on(async {
                    let browser = Browser::launch(engine_config.clone())
                        .map_err(|e| e.to_string())?;
                    let mut page = browser.new_page();
                    // Lazy JS init: do NOT navigate to about:blank
                    // here. That parses the engine bootstrap (~15ms)
                    // only for the first real navigation to parse it
                    // again. Session::handle calls ensure_js() before
                    // the first command that needs script execution;
                    // a session whose first command is a navigation
                    // never pays for the blank document at all.
                    // Locale/timezone must be real for this session:
                    // verify against ICU and apply Accept-Language
                    // before the session is handed out. An ICU-rejected
                    // tag fails session creation, never a silent echo.
                    // (This validation needs JS, so locale/timezone
                    // sessions initialise eagerly here.)
                    if engine_config.locale.is_some()
                        || engine_config.timezone.is_some()
                    {
                        page.ensure_js().await.map_err(|e| e.to_string())?;
                        page.validate_intl(
                            engine_config.locale.as_deref(),
                            engine_config.timezone.as_deref(),
                        )
                        .map_err(|e| e.to_string())?;
                        if let Some(locale) = &engine_config.locale {
                            page.set_locale(Some(locale.clone()))
                                .await
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    Ok::<(Browser, Page), String>((browser, page))
                        })
                    }),
                ) {
                    Ok(init) => init,
                    Err(payload) => Err(format!(
                        "engine launch panicked: {}",
                        panic_message(&*payload)
                    )),
                };
                let (browser, page) = match init {
                    Ok(pair) => {
                        *thread_shared.dialogs.lock().unwrap() =
                            Some(pair.0.dialog_handle());
                        *thread_shared.intercept.lock().unwrap() =
                            Some(pair.0.intercept().clone());
                        let _ = ready_tx.send(Ok(pair.0.user_agent()));
                        pair
                    }
                    Err(message) => {
                        let _ = ready_tx.send(Err(message));
                        return;
                    }
                };
                let mut session = Session {
                    browser,
                    shared: thread_shared,
                    windows: vec![Window {
                        handle: thread_window_handle,
                        page,
                        name: String::new(),
                        script_opened: false,
            opener: None,
            planned_navigation: false,
                        state: WindowState::Normal,
                        restore_rect: engine_config.viewport,
                        user_context: "default".to_string(),
                        extra_headers: HashMap::new(),
                        frame_closed: false,
                    frame_closed_depth: None,
                        frame_path: Vec::new(),
                        geometry_dirty: true,
                    }],
                    current: Some(0),
                    session_id: thread_session_id.clone(),
                    next_window: 1,
                    next_promise: 0,
                    timeouts,
                    wait_strategy,
                    capture_enabled,
                    strict_file_interactability,
                    proxy_handles: HashMap::new(),
                    download_dir: thread_download_dir,
                    downloads: Vec::new(),
                    download_scan_cursor: 0,
                    authenticators: thread_webauthn_store,
                    next_authenticator: 0,
                    preload_scripts: Vec::new(),
                    emulation_overrides: HashMap::new(),
                    log_hook_enabled: true,
                    browser_log: Vec::new(),
                    session_events: Vec::new(),
                    bidi_context_snapshot: Vec::new(),
                    bidi_child_nav: HashMap::new(),
                    bidi_child_nav_since: HashMap::new(),
                    bidi_worker_realms: Vec::new(),
                    next_worker_realm: 0,
                    last_queue_drain: None,
                    bidi_history_suppress: HashMap::new(),
                    bidi_last_navigation: HashMap::new(),
                    bidi_capture_cursor: HashMap::new(),
                    downloads_denied: false,
                    driver_base: thread_driver_base,
                    bidi_download_cursor: 0,
                    screen: engine_config
                        .screen
                        .unwrap_or(engine_config.viewport),
                    cdp_nodes: HashMap::new(),
                    cdp_backend_nodes: HashMap::new(),
                    cdp_next_node: 100,
                    cdp_streams: HashMap::new(),
                    cdp_storage_quotas: HashMap::new(),
                    cdp_next_stream: 1,
                    cdp_worlds: Vec::new(),
                    cdp_context_seq: 1,
                    cdp_objects: HashMap::new(),
                    cdp_next_object: 1,
                    bidi_collectors: Vec::new(),
                    next_collector: 1,
                    user_contexts: HashMap::new(),
                    next_user_context: 1,
                    download_dir_owned,
                    cdp_browser_context,
                    known_elements: HashMap::new(),
                    known_shadows: HashMap::new(),
                    classic_refs: HashMap::new(),
                    classic_ref_by_engine: HashMap::new(),
                    next_classic_ref: 0,
                    gpc: false,
                    window_positions: HashMap::new(),
                    credential_properties: HashMap::new(),
                };
                // Idle pump: while no command is queued, page
                // timers/fetch/frame work progress on their real
                // wakers (a setTimeout alert opens while the
                // client sleeps, as in a real browser). Commands
                // preempt the pump via biased select; once every
                // page reports full idle the pump parks on the
                // command channel alone until the next command
                // schedules new page work.
                let mut pump_exhausted = false;
                loop {
                    let command = runtime.block_on(async {
                        loop {
                            if pump_exhausted {
                                return cmd_rx.recv().await;
                            }
                            tokio::select! {
                                biased;
                                command = cmd_rx.recv() => return command,
                                idle = session.pump_idle_turns() => {
                                    if idle {
                                        pump_exhausted = true;
                                    }
                                }
                            }
                        }
                    });
                    pump_exhausted = false;
                    let Some(command) = command else {
                        break;
                    };
                    let op = command.op;
                    let outcome = std::panic::catch_unwind(
                        std::panic::AssertUnwindSafe(|| {
                            runtime.block_on(session.handle(op))
                        }),
                    );
                    let (result, close) = match outcome {
                        Ok(pair) => pair,
                        Err(payload) => (
                            Err(WdError::new(
                                500,
                                "unknown error",
                                format!(
                                    "internal error: session command                                      panicked ({}); this session was                                      closed, the driver and other                                      sessions are unaffected — create                                      a new session",
                                    panic_message(&*payload)
                                ),
                            )),
                            true,
                        ),
                    };
                    let _ = command.reply.send(result);
                    if close {
                        break;
                    }
                }
                // Channel closed (driver shutdown / client gone):
                // persist profile before the thread dies (A20/G9).
                session.browser.save_storage();
                if session.download_dir_owned {
                    let _ = std::fs::remove_dir_all(&session.download_dir);
                }
                server.sessions.lock().unwrap().remove(&thread_session_id);
                server.shared_sessions.lock().unwrap().remove(&thread_session_id);
                server.webauthn_stores.lock().unwrap().remove(&thread_session_id);
            })
            .map_err(|e| WdError::session_not_created(format!("cannot spawn session thread: {e}")))?;

        let session_user_agent = match ready_rx
            .recv_timeout(Duration::from_secs(30))
        {
            Ok(Ok(user_agent)) => user_agent,
            Ok(Err(message)) => {
                return Err(WdError::session_not_created(format!(
                    "engine launch failed: {message}"
                )))
            }
            Err(_) => {
                return Err(WdError::session_not_created(
                    "engine launch timed out after 30s",
                ))
            }
        };
        self.sessions
            .lock()
            .unwrap()
            .insert(session_id.clone(), cmd_tx);
        self.webauthn_stores
            .lock()
            .unwrap()
            .insert(session_id.clone(), webauthn_store);
        self.shared_sessions
            .lock()
            .unwrap()
            .insert(session_id.clone(), shared);

        let mut capabilities = json!({
            "browserName": "rapidon",
            "browserVersion": VERSION,
            "platformName": host_platform_name(),
            "acceptInsecureCerts": settings.engine.accept_insecure_certs,
            "pageLoadStrategy": settings.page_load_strategy,
            "timeouts": settings.timeouts.to_json(),
            "proxy": settings.proxy_description,
            "setWindowRect": true,
            "strictFileInteractability": settings.strict_file_interactability,
            "unhandledPromptBehavior": settings.prompt_behavior_echo,
            "userAgent": session_user_agent,
            "rapidon:engine": "obscura",
            "rapidon:options": {
                "headless": true,
                "captureNetwork": settings.capture_enabled,
                "allowPrivateNetwork": settings.engine.allow_private_network,
                "allowFileAccess": settings.engine.allow_file_access,
            },
        });
        if !settings.ignored_chrome_args.is_empty() {
            capabilities["rapidon:ignoredChromeArgs"] =
                json!(settings.ignored_chrome_args);
        }
        if !settings.ignored_chrome_options.is_empty() {
            capabilities["rapidon:ignoredChromeOptions"] =
                json!(settings.ignored_chrome_options);
        }
        // Echoed only because they are applied (validated against
        // ICU during spawn); the Python SDK treats the echo as proof.
        if let Some(locale) = &settings.engine.locale {
            capabilities["rapidon:options"]["locale"] = json!(locale);
        }
        if let Some(timezone) = &settings.engine.timezone {
            capabilities["rapidon:options"]["timezone"] = json!(timezone);
        }
        capabilities["rapidon:options"]["downloadDir"] =
            json!(thread_download_dir_echo.to_string_lossy());
        if let Some(dir) = &settings.engine.user_data_dir {
            capabilities["rapidon:options"]["userDataDir"] =
                json!(dir.to_string_lossy());
        }
        if let Some(version) = &settings.engine.browser_version {
            capabilities["rapidon:options"]["browserVersion"] = json!(version);
        }
        if let Some(platform) = &settings.engine.platform {
            capabilities["rapidon:options"]["platform"] = json!(platform);
        }
        if let Some((w, h)) = settings.engine.screen {
            capabilities["rapidon:options"]["screen"] =
                json!({"width": w, "height": h});
        }
        // Selenium CDP discovery (round 7 task 6): se:cdp is
        // the same per-session CDP WebSocket as rapidon:cdpUrl,
        // and se:cdpVersion is always advertised with it (never
        // se:cdp alone: Selenium's bidi_connection/start_devtools
        // split it for import_devtools and crash without it).
        let cdp_url = format!("ws://{authority}/session/{session_id}/cdp");
        capabilities["rapidon:cdpUrl"] = json!(cdp_url.clone());
        capabilities["se:cdp"] = json!(cdp_url);
        capabilities["se:cdpVersion"] = json!(CDP_VERSION);
        if settings.bidi_requested {
            // W3C shape: the session id is the last path segment
            // (ws://host/session/{id}); the official WPT BiDi
            // client rejects any other shape. The legacy
            // /session/{id}/bidi route stays accepted below for
            // clients that hard-coded it.
            capabilities["webSocketUrl"] = json!(format!(
                "ws://{authority}/session/{session_id}"
            ));
        }
        tracing::info!(
            target: "rapidon_driver",
            session = %session_id,
            "session created"
        );
        eprintln!("rapidon-driver: session {session_id} created");
        Ok(json!({
            "sessionId": session_id,
            "capabilities": capabilities,
        }))
    }

    pub(crate) fn session_exists(&self, session_id: &str) -> bool {
        self.sessions.lock().unwrap().contains_key(session_id)
    }

    pub(crate) fn forget_session(&self, session_id: &str) {
        self.sessions.lock().unwrap().remove(session_id);
        self.webauthn_stores.lock().unwrap().remove(session_id);
        self.shared_sessions.lock().unwrap().remove(session_id);
        self.cdp_browser_contexts
            .lock()
            .unwrap()
            .remove(session_id);
    }

    pub(crate) fn delete_session(&self, session_id: &str) -> WdResult {
        let result = self.session_command(session_id, Op::DeleteSession);
        self.forget_session(session_id);
        result
    }

    pub(crate) fn prompt_owner(&self, session_id: &str) -> String {
        self.shared_sessions
            .lock()
            .unwrap()
            .get(session_id)
            .map(|shared| shared.prompt_owner.lock().unwrap().clone())
            .unwrap_or_default()
    }

    pub(crate) fn prompt_kind(&self, session_id: &str) -> String {
        self.shared_sessions
            .lock()
            .unwrap()
            .get(session_id)
            .and_then(|shared| {
                shared
                    .dialog_handle()
                    .and_then(|h| h.pending())
                    .map(|dialog| dialog.kind)
            })
            .unwrap_or_default()
    }

    pub(crate) fn clear_prompt_user_text(&self, session_id: &str) {
        if let Some(shared) =
            self.shared_sessions.lock().unwrap().get(session_id)
        {
            *shared.prompt_user_text.lock().unwrap() = None;
        }
    }

    pub(crate) fn session_command(&self, session_id: &str, op: Op) -> WdResult {
        let shared = self
            .shared_sessions
            .lock()
            .unwrap()
            .get(session_id)
            .cloned();
        // Round 5h BiDi paused requests block the session thread
        // inside navigation/fetch exactly like modal dialogs, so
        // continue/fail/provide and event polling while paused
        // are served off that thread through the shared
        // interception state.
        if let Some(shared) = &shared {
            match &op {
                Op::BiDiContinueRequest { params }
                | Op::BiDiFailRequest { params }
                | Op::BiDiProvideResponse { params }
                | Op::BiDiContinueResponse { params }
                | Op::BiDiContinueWithAuth { params } => {
                    return resolve_paused_request(shared, &op, params);
                }
                Op::BiDiRemoveIntercept { id } => {
                    // Removing an intercept must not queue
                    // behind the request it paused (the
                    // session thread is blocked inside that
                    // fetch/navigation): remove it from the
                    // shared interception state off-thread.
                    // Already-paused requests stay paused
                    // (spec); the engine phase mask re-syncs
                    // on the next session-thread command.
                    let removed = shared
                        .intercept_state()
                        .map(|intercept| {
                            intercept
                                .lock()
                                .unwrap()
                                .remove_bidi_intercept(id)
                        })
                        .unwrap_or(false);
                    return if removed {
                        Ok(Value::Null)
                    } else {
                        Err(WdError::invalid_argument(format!(
                            "no such intercept {id:?}"
                        )))
                    };
                }
                Op::BiDiPoll { after } => {
                    let _paused = shared.drain_paused_events();
                    let busy = shared
                        .pending_commands
                        .load(std::sync::atomic::Ordering::SeqCst)
                        > 0;
                    // Only a busy session thread forces the
                    // off-thread early return; a merely
                    // paused request with a free session
                    // thread still gets the full harvest,
                    // so other contexts' completed events
                    // are not starved behind the pause.
                    if busy {
                        // A prompt opened by the in-flight
                        // command (script.evaluate alert) must
                        // surface now, not after it is handled.
                        shared.drain_dialog_log();
                        if let Some(dialog) = shared
                            .dialog_handle()
                            .and_then(|h| h.pending())
                        {
                            shared.record_prompt_opened(
                                &dialog.kind,
                                &dialog.message,
                                &dialog.default_value,
                                &dialog.owner,
                            );
                        }
                        return Ok(shared.drain_bidi_events(*after));
                    }
                }
                _ => {}
            }
            // A command that replaces the document (or ends
            // the session) must not queue behind a navigation
            // still blocked on a paused intercept: release it
            // first (see release_paused_requests). Only when
            // another command is actually in flight — a fresh
            // navigation whose own request will pause is not
            // disturbed.
            let busy = shared
                .pending_commands
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0;
            match &op {
                Op::DeleteSession => {
                    shared.release_paused_requests(false);
                }
                Op::Navigate(_)
                | Op::Back
                | Op::Forward
                | Op::Refresh
                | Op::BiDiNavigate { .. }
                | Op::BiDiReload { .. }
                | Op::BiDiTraverse { .. }
                | Op::CloseWindow
                | Op::BiDiCloseContext { .. }
                    if busy =>
                {
                    // Release every paused request, not just
                    // document ones: the session thread is
                    // blocked inside the command that paused
                    // (e.g. execute_async fetch at
                    // authRequired), so this navigation can
                    // never run until it resolves (round 9
                    // verification: phase_auth_required
                    // test_no_authentication queued behind
                    // the previous test's blocked auth fetch
                    // in another tab). A browser would keep
                    // a fetch in another tab blocked; the
                    // single session thread cannot, and
                    // deadlocking the session is worse.
                    shared.release_paused_requests(false);
                }
                _ => {}
            }
        }
        // Prompt-exempt commands that still queue on the session
        // thread (set timeouts, release actions, switch window)
        // answer from shared state while a prompt is open; the
        // queued op applies once the prompt is handled.
        let mut exempt_early: Option<WdResult> = None;
        let pending_guard = shared.as_ref().map(|shared| {
            shared
                .pending_commands
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            PendingCommand(shared.clone())
        });
        // Round 5 modal dialogs freeze page JS on the session
        // thread. Alert commands and BiDi event draining are
        // served off that thread through the shared dialog handle;
        // queueing them behind the triggering command would
        // deadlock.
        if let Some(shared) = &shared {
            if let Some(dialogs) = shared.dialog_handle() {
                // Alert commands with no current top-level browsing
                // context fail `no such window` before `no such
                // alert` (W3C get/accept/dismiss/send alert text).
                if matches!(
                    op,
                    Op::AlertText
                        | Op::AlertAccept
                        | Op::AlertDismiss
                        | Op::AlertSendText(_)
                ) && shared.current_context.lock().unwrap().is_empty()
                {
                    return Err(WdError::new(
                        404,
                        "no such window",
                        "no current window; switch to a window handle first",
                    ));
                }
                // Tab-modal prompt: it belongs to the window
                // that opened it; from another window there is
                // no such alert (it is still open there).
                if matches!(
                    op,
                    Op::AlertText
                        | Op::AlertAccept
                        | Op::AlertDismiss
                        | Op::AlertSendText(_)
                ) {
                    let owner = shared.prompt_owner.lock().unwrap().clone();
                    let current =
                        shared.current_context.lock().unwrap().clone();
                    let owner_top =
                        owner.split("/frame-").next().unwrap_or(&owner);
                    let current_top =
                        current.split("/frame-").next().unwrap_or(&current);
                    if !owner.is_empty() && owner_top != current_top {
                        return Err(WdError::new(
                            404,
                            "no such alert",
                            "no alert is open in the current window",
                        ));
                    }
                }
                // A tab-modal prompt owned by another window
                // does not block closing the current one.
                let close_other_window = matches!(op, Op::CloseWindow)
                    && dialogs.is_open()
                    && {
                        let owner =
                            shared.prompt_owner.lock().unwrap().clone();
                        let current = shared
                            .current_context
                            .lock()
                            .unwrap()
                            .clone();
                        !owner.is_empty() && owner != current
                    };
                match &op {
                    Op::BiDiHandleUserPrompt { accept, user_text } => {
                        // Context ownership was validated by the
                        // BiDi layer; the classic current-window
                        // owner check must not apply here.
                        let Some(dialog) = dialogs.pending() else {
                            return Err(WdError::new(
                                404,
                                "no such alert",
                                "no alert is open",
                            ));
                        };
                        shared.record_prompt_opened(
                            &dialog.kind,
                            &dialog.message,
                            &dialog.default_value,
                            &dialog.owner,
                        );
                        if let Some(text) = user_text {
                            dialogs.send_text(text).map_err(WdError::from)?;
                            *shared.prompt_user_text.lock().unwrap() =
                                Some(text.clone());
                        } else if *accept && dialog.kind == "prompt" {
                            // No userText: answer empty, and the
                            // closed event carries no userText.
                            dialogs
                                .send_text("")
                                .map_err(WdError::from)?;
                        }
                        let result = if *accept {
                            dialogs.accept()
                        } else {
                            dialogs.dismiss()
                        };
                        return match result {
                            Ok(()) => {
                                shared.record_prompt_closed(*accept);
                                Ok(Value::Null)
                            }
                            Err(e) => Err(WdError::from(e)),
                        };
                    }
                    Op::AlertText => {
                        return match dialogs.pending() {
                            Some(dialog) => Ok(json!(dialog.message)),
                            None => Err(WdError::new(
                                404,
                                "no such alert",
                                "no alert is open",
                            )),
                        };
                    }
                    Op::AlertAccept | Op::AlertDismiss => {
                        let accepted = matches!(op, Op::AlertAccept);
                        let result = if accepted {
                            dialogs.accept()
                        } else {
                            dialogs.dismiss()
                        };
                        return match result {
                            Ok(()) => {
                                shared.record_prompt_closed(accepted);
                                Ok(Value::Null)
                            }
                            Err(e) => Err(WdError::from(e)),
                        };
                    }
                    Op::AlertSendText(text) => {
                        let result = dialogs.send_text(text);
                        if result.is_ok() {
                            *shared.prompt_user_text.lock().unwrap() =
                                Some(text.clone());
                        }
                        return result
                            .map(|_| Value::Null)
                            .map_err(WdError::from);
                    }
                    Op::Cdp { method, params }
                        if method == "Page.handleJavaScriptDialog" =>
                    {
                        // Must not queue behind the frozen session
                        // thread (same rule as alert endpoints).
                        let accept = params
                            .get("accept")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        if let Some(text) =
                            params.get("promptText").and_then(|v| v.as_str())
                        {
                            let _ = dialogs.send_text(text);
                        }
                        let result = if accept {
                            dialogs.accept()
                        } else {
                            dialogs.dismiss()
                        };
                        return match result {
                            Ok(()) => {
                                shared.record_prompt_closed(accept);
                                Ok(json!({"result": {}}))
                            }
                            Err(e) => Ok(json!({"error": {
                                "code": -32000,
                                "message": e.to_string(),
                            }})),
                        };
                    }
                    Op::BiDiPoll { after } if dialogs.is_open() => {
                        shared.drain_dialog_log();
                        if let Some(dialog) = dialogs.pending() {
                            shared.record_prompt_opened(
                                &dialog.kind,
                                &dialog.message,
                                &dialog.default_value,
                                &dialog.owner,
                            );
                        }
                        return Ok(shared.drain_bidi_events(*after));
                    }
                    // Commands whose W3C algorithm has no
                    // user-prompt handling: they succeed while a
                    // prompt is open and leave it open, for every
                    // unhandledPromptBehavior. Read-only ones
                    // answer from the shared mirrors; mutating
                    // ones also queue so the session thread applies
                    // them in order once the prompt is handled.
                    Op::WindowHandle if dialogs.is_open() => {
                        let handle =
                            shared.current_context.lock().unwrap().clone();
                        if handle.is_empty() {
                            return Err(WdError::new(
                                404,
                                "no such window",
                                "no current window; switch to a window \
                                 handle first",
                            ));
                        }
                        return Ok(json!(handle));
                    }
                    Op::WindowHandles if dialogs.is_open() => {
                        return Ok(json!(
                            shared.window_handles.lock().unwrap().clone()
                        ));
                    }
                    Op::GetTimeouts if dialogs.is_open() => {
                        return Ok(
                            shared.timeouts.lock().unwrap().to_json()
                        );
                    }
                    Op::SetTimeouts(value) if dialogs.is_open() => {
                        let mut mirror =
                            shared.timeouts.lock().unwrap();
                        match mirror.apply(value, false) {
                            Ok(()) => {
                                exempt_early = Some(Ok(Value::Null));
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Op::ReleaseActions | Op::BiDiReleaseActions { .. }
                        if dialogs.is_open() =>
                    {
                        exempt_early = Some(Ok(Value::Null));
                    }
                    Op::SwitchWindow(handle) if dialogs.is_open() => {
                        if !shared
                            .window_handles
                            .lock()
                            .unwrap()
                            .contains(handle)
                        {
                            return Err(WdError::new(
                                404,
                                "no such window",
                                format!("no such window: {handle}"),
                            ));
                        }
                        // Record the prompt's owning window
                        // before the switch changes current.
                        if let Some(dialog) = dialogs.pending() {
                            shared.record_prompt_opened(
                                &dialog.kind,
                                &dialog.message,
                                &dialog.default_value,
                                &dialog.owner,
                            );
                        }
                        *shared.current_context.lock().unwrap() =
                            handle.clone();
                        exempt_early = Some(Ok(Value::Null));
                    }
                    Op::CloseWindow if close_other_window => {
                        let current = shared
                            .current_context
                            .lock()
                            .unwrap()
                            .clone();
                        let mut handles =
                            shared.window_handles.lock().unwrap();
                        handles.retain(|h| h != &current);
                        let remaining = handles.clone();
                        drop(handles);
                        shared.current_context.lock().unwrap().clear();
                        exempt_early = Some(Ok(json!(remaining)));
                    }
                    Op::DeleteSession => {
                        // Resolve any open dialog so the frozen
                        // session thread can finish and exit.
                        let _ = dialogs.dismiss();
                        shared.record_prompt_closed(false);
                    }
                    _ => {
                        // W3C "handle user prompts", applied when a
                        // command arrives while a prompt is open
                        // (the prompt froze page JS on the session
                        // thread when it appeared; it was not
                        // auto-handled then):
                        //   accept / dismiss: resolve it, then run
                        //     this command normally;
                        //   accept and notify / dismiss and notify
                        //     (the default): resolve it, fail this
                        //     command with unexpected alert open;
                        //   ignore: leave it open, fail this
                        //     command with unexpected alert open.
                        // Switch to frame / parent frame also have
                        // no prompt handling in W3C, but validating
                        // them needs the frozen session thread's DOM
                        // state; CDP commands likewise never resolve
                        // the prompt here. Those fail with unexpected
                        // alert open and leave it open (declared
                        // limit). The other prompt-exempt commands
                        // are served above from shared state.
                        if let Some(dialog) = dialogs.pending() {
                            shared.record_prompt_opened(
                                &dialog.kind,
                                &dialog.message,
                                &dialog.default_value,
                                &dialog.owner,
                            );
                            let exempt = matches!(
                                op,
                                Op::SwitchFrame(_)
                                    | Op::ParentFrame
                                    | Op::Cdp { .. }
                            );
                            if exempt {
                                return Err(WdError::unexpected_alert(
                                    &dialog.message,
                                ));
                            }
                            // Per-type handler from the
                            // capability object form, falling
                            // back to its "default" entry, then
                            // to the engine-wide behaviour.
                            let behavior = {
                                let handlers =
                                    shared.prompt_handlers.lock().unwrap();
                                let kind = match dialog.kind.as_str() {
                                    "beforeunload" => "beforeUnload",
                                    other => other,
                                };
                                handlers
                                    .get(kind)
                                    .or_else(|| handlers.get("default"))
                                    .cloned()
                                    .unwrap_or_else(|| dialogs.behavior())
                            };
                            match behavior.as_str() {
                                "accept" => {
                                    let _ = dialogs.accept();
                                    shared.record_prompt_closed(true);
                                }
                                "dismiss" => {
                                    let _ = dialogs.dismiss();
                                    shared.record_prompt_closed(false);
                                }
                                "accept and notify" => {
                                    let _ = dialogs.accept();
                                    shared.record_prompt_closed(true);
                                    return Err(
                                        WdError::unexpected_alert(
                                            &dialog.message,
                                        ),
                                    );
                                }
                                "ignore" => {
                                    return Err(
                                        WdError::unexpected_alert(
                                            &dialog.message,
                                        ),
                                    );
                                }
                                // "dismiss and notify" (default) and
                                // any unexpected value.
                                _ => {
                                    let _ = dialogs.dismiss();
                                    shared.record_prompt_closed(false);
                                    return Err(
                                        WdError::unexpected_alert(
                                            &dialog.message,
                                        ),
                                    );
                                }
                            }
                            // accept/dismiss: fall through and queue
                            // the command; it runs once the frozen
                            // triggering command finishes.
                        }
                    }
                }
            }
        }
        // What to return if this command itself opens a dialog:
        // the command succeeds with the dialog left open. That is
        // the W3C contract for click-like commands and navigation,
        // and for script execution the prompt aborts the script
        // with a `null` result (it does not fail the command with
        // unexpected alert open, and an async script aborted by a
        // prompt is not a script timeout). The session thread stays
        // frozen inside the command until the dialog is resolved
        // off-thread; its eventual reply is discarded. BiDi
        // evaluate is deliberately absent: it must block until the
        // prompt is handled, then return the script's real result.
        let bidi_navigation = matches!(
            op,
            Op::BiDiNavigate { .. }
                | Op::BiDiReload { .. }
                | Op::BiDiTraverse { .. }
                | Op::BiDiCloseContext { .. }
        );
        let dialog_early: Option<WdResult> = exempt_early.or_else(|| match &op {
            Op::ElementClick(_)
            | Op::ElementValue { .. }
            | Op::ElementClear(_)
            | Op::ElementSubmit(_)
            | Op::Actions(_)
            | Op::Navigate(_)
            | Op::Back
            | Op::Forward
            | Op::Refresh
            | Op::ExecuteSync { .. }
            | Op::ExecuteAsync { .. }
            | Op::BiDiActions { .. }
            | Op::BiDiReload { .. }
            | Op::BiDiTraverse { .. }
            | Op::BiDiCloseContext { .. } => Some(Ok(Value::Null)),
            Op::BiDiNavigate { url, .. } => Some(Ok(json!({
                "navigation": shared
                    .as_ref()
                    .map(|shared| {
                        format!(
                            "navigation-{}",
                            shared
                                .bidi_seq
                                .load(std::sync::atomic::Ordering::SeqCst)
                                + 1
                        )
                    })
                    .unwrap_or_else(|| "navigation-1".to_string()),
                "url": url,
            }))),
            _ => None,
        });
        let sender = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or_else(|| WdError::invalid_session(session_id))?;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        match sender.try_send(Command { op, reply: reply_tx }) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                return Err(WdError::new(
                    500,
                    "unknown error",
                    format!(
                        "session command queue is full ({SESSION_QUEUE});                          slow down or open another session"
                    ),
                ));
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                // C18 connection recovery: a dead session thread
                // is forgotten, the driver stays ready, and the
                // client can create a fresh session.
                self.forget_session(session_id);
                return Err(WdError::invalid_session(session_id));
            }
        }
        if dialog_early.is_none() {
            return reply_rx.recv().map_err(|_| {
                self.forget_session(session_id);
                WdError::invalid_session(session_id)
            })?;
        }
        loop {
            match reply_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(WdError::invalid_session(session_id));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(shared) = &shared {
                        shared.drain_dialog_log();
                        if let Some(dialog) =
                            shared.dialog_handle().and_then(|h| h.pending())
                        {
                            shared.record_prompt_opened(
                                &dialog.kind,
                                &dialog.message,
                                &dialog.default_value,
                                &dialog.owner,
                            );
                            // A beforeunload prompt blocking a
                            // BiDi navigation/reload/traverse is
                            // not an early success: the command
                            // completes (or fails unknown error)
                            // only after the prompt is handled.
                            if !(bidi_navigation
                                && dialog.kind == "beforeunload")
                            {
                                return dialog_early.unwrap();
                            }
                        }
                    }
                }
            }
        }
    }

    /// I2: token check for HTTP + WebSocket upgrades.
    pub(crate) fn authorized(&self, presented: Option<&str>) -> bool {
        match &self.config.auth_token {
            None => true,
            Some(expected) => presented
                .map(|token| constant_time_eq(token, expected))
                .unwrap_or(false),
        }
    }

    fn route(
        self: &Arc<Self>,
        method: &str,
        segments: &[String],
        body: &Value,
        host: Option<&str>,
    ) -> WdResult {
        // Round 7 task 9: Selenium 3 / Grid clients address every
        // endpoint under /wd/hub. The prefix is optional and
        // purely syntactic — strip it once here so all routes
        // (status, session, CDP discovery, webauthn bridge) work
        // identically with and without it.
        let segments = strip_wd_hub(segments);
        let seg: Vec<&str> = segments.iter().map(|s| s.as_str()).collect();
        match (method, seg.as_slice()) {
            ("GET", ["status"]) | ("GET", []) => {
                // W3C readiness state: false exactly when the
                // maximum active sessions equals the active count
                // (this driver serves MAX_SESSIONS concurrently,
                // so one running session is still ready).
                let sessions = self.sessions.lock().unwrap().len();
                let ready = sessions < MAX_SESSIONS;
                Ok(json!({
                    "ready": ready,
                    "message": if ready {
                        "RAPIDON driver ready"
                    } else {
                        "RAPIDON driver at maximum active sessions"
                    },
                    "build": {"version": VERSION},
                    "os": {"name": std::env::consts::OS},
                    "rapidon:engine": "obscura",
                    "sessions": sessions,
                    "maxSessions": MAX_SESSIONS,
                    "rapidon:addressSpace": address_space::status_json(),
                    "authRequired": self.config.auth_token.is_some(),
                }))
            }
            ("POST", ["session"]) => self.create_session(body, host),
            // CDP discovery (H1): same driver, per-session CDP
            // endpoints listed with their WebSocket URLs.
            ("GET", ["json", "version"]) => Ok(json!({
                "Browser": format!("rapidon/{VERSION}"),
                "Protocol-Version": "1.3",
                // Same DevTools binding version as the
                // se:cdpVersion session capability.
                "se:cdpVersion": CDP_VERSION,
                "User-Agent": "rapidon-driver",
                "V8-Version": "obscura",
                "webSocketDebuggerUrl": format!(
                    "ws://{}/cdp",
                    host.unwrap_or("127.0.0.1")
                ),
            })),
            ("GET", ["json"]) | ("GET", ["json", "list"]) => {
                let sessions: Vec<String> = self
                    .sessions
                    .lock()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect();
                Ok(Value::Array(
                    sessions
                        .iter()
                        .map(|id| json!({
                            "id": id,
                            "type": "page",
                            "title": "rapidon session",
                            "url": "about:blank",
                            "webSocketDebuggerUrl": format!(
                                "ws://{}/session/{id}/cdp",
                                host.unwrap_or("127.0.0.1")
                            ),
                        }))
                        .collect(),
                ))
            }
            ("DELETE", ["session", id]) => {
                let result = self.session_command(id, Op::DeleteSession);
                self.sessions.lock().unwrap().remove(*id);
                result
            }
            ("POST", ["session", id, "rapidon", "webauthn", "bridge"]) => {
                let store = self
                    .webauthn_stores
                    .lock()
                    .unwrap()
                    .get(*id)
                    .cloned();
                match store {
                    Some(store) => webauthn::bridge(&store, body),
                    None => Err(WdError::invalid_session(id)),
                }
            }
            _ if seg.first() == Some(&"session") && seg.len() >= 3 => {
                self.session_route(method, &seg[1..], body)
            }
            _ => Err(WdError::unknown_command(format!(
                "unknown command: {method} /{}",
                segments.join("/")
            ))),
        }
    }

    fn session_route(&self, method: &str, seg: &[&str], body: &Value) -> WdResult {
        // seg[0] is the session id.
        let id = seg[0];
        let rest = &seg[1..];
        let str_field = |key: &str| -> Result<String, WdError> {
            body.get(key)
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .ok_or_else(|| {
                    WdError::invalid_argument(format!("missing string field {key:?}"))
                })
        };
        let op = match (method, rest) {
            ("POST", ["url"]) => Op::Navigate(str_field("url")?),
            ("GET", ["url"]) => Op::GetUrl,
            ("GET", ["title"]) => Op::Title,
            ("GET", ["source"]) => Op::Source,
            ("GET", ["screenshot"]) => Op::Screenshot,
            ("POST", ["back"]) => Op::Back,
            ("POST", ["forward"]) => Op::Forward,
            ("POST", ["refresh"]) => Op::Refresh,
            ("POST", ["element"]) => Op::Find {
                using: str_field("using")?,
                value: str_field("value")?,
                scope: FindScope::Document,
                many: false,
            },
            ("POST", ["elements"]) => Op::Find {
                using: str_field("using")?,
                value: str_field("value")?,
                scope: FindScope::Document,
                many: true,
            },
            ("GET", ["element", "active"]) => Op::ActiveElement,
            ("POST", ["element", eid, "element"]) => Op::Find {
                using: str_field("using")?,
                value: str_field("value")?,
                scope: FindScope::Element(eid.to_string()),
                many: false,
            },
            ("POST", ["element", eid, "elements"]) => Op::Find {
                using: str_field("using")?,
                value: str_field("value")?,
                scope: FindScope::Element(eid.to_string()),
                many: true,
            },
            ("POST", ["shadow", sid, "element"]) => Op::Find {
                using: str_field("using")?,
                value: str_field("value")?,
                scope: FindScope::Shadow(sid.to_string()),
                many: false,
            },
            ("POST", ["shadow", sid, "elements"]) => Op::Find {
                using: str_field("using")?,
                value: str_field("value")?,
                scope: FindScope::Shadow(sid.to_string()),
                many: true,
            },
            ("POST", ["element", eid, "click"]) => Op::ElementClick(eid.to_string()),
            ("POST", ["element", eid, "value"]) => Op::ElementValue {
                id: eid.to_string(),
                // W3C "text"; legacy JSONWP "value" array of chars.
                text: match body.get("text").and_then(|v| v.as_str()) {
                    Some(text) => text.to_string(),
                    None => match body.get("value").and_then(|v| v.as_array()) {
                        Some(chars) => chars
                            .iter()
                            .filter_map(|c| c.as_str())
                            .collect::<Vec<_>>()
                            .join(""),
                        None => {
                            return Err(WdError::invalid_argument(
                                "element value requires \"text\" string",
                            ))
                        }
                    },
                },
            },
            ("POST", ["element", eid, "clear"]) => Op::ElementClear(eid.to_string()),
            // JSONWP/W3C element submit (Java/C#/Ruby clients call
            // the endpoint; Selenium Python goes through script).
            ("POST", ["element", eid, "submit"]) => {
                Op::ElementSubmit(eid.to_string())
            }
            ("GET", ["element", eid, "text"]) => Op::ElementText(eid.to_string()),
            ("GET", ["element", eid, "attribute", name]) => Op::ElementAttribute {
                id: eid.to_string(),
                name: name.to_string(),
            },
            ("GET", ["element", eid, "property", name]) => Op::ElementProperty {
                id: eid.to_string(),
                name: name.to_string(),
            },
            ("GET", ["element", eid, "displayed"]) => Op::ElementDisplayed(eid.to_string()),
            ("GET", ["element", eid, "enabled"]) => Op::ElementEnabled(eid.to_string()),
            ("GET", ["element", eid, "selected"]) => Op::ElementSelected(eid.to_string()),
            ("GET", ["element", eid, "name"]) => Op::ElementName(eid.to_string()),
            ("GET", ["element", eid, "rect"]) => Op::ElementRect(eid.to_string()),
            ("GET", ["element", eid, "css", property]) => Op::ElementCss {
                id: eid.to_string(),
                property: property.to_string(),
            },
            ("GET", ["element", eid, "screenshot"]) => {
                Op::ElementScreenshot(eid.to_string())
            }
            ("GET", ["element", eid, "shadow"]) => Op::ShadowRoot(eid.to_string()),
            ("POST", ["execute", "sync"]) => Op::ExecuteSync {
                script: str_field("script")?,
                args: body.get("args").cloned().unwrap_or(json!([])),
            },
            ("POST", ["execute", "async"]) => Op::ExecuteAsync {
                script: str_field("script")?,
                args: body.get("args").cloned().unwrap_or(json!([])),
            },
            ("GET", ["cookie"]) => Op::GetCookies,
            ("POST", ["cookie"]) => Op::AddCookie(body.clone()),
            ("DELETE", ["cookie"]) => Op::DeleteAllCookies,
            ("GET", ["cookie", name]) => Op::GetCookie(name.to_string()),
            ("DELETE", ["cookie", name]) => Op::DeleteCookie(name.to_string()),
            ("GET", ["timeouts"]) => Op::GetTimeouts,
            ("POST", ["timeouts"]) => Op::SetTimeouts(body.clone()),
            ("GET", ["window"]) => Op::WindowHandle,
            ("GET", ["window", "handles"]) => Op::WindowHandles,
            ("POST", ["window"]) => {
                // Switch window (body {handle}); new-window is
                // POST /window/new in W3C, handled below.
                match body.get("handle").and_then(|v| v.as_str()) {
                    Some(handle) => Op::SwitchWindow(handle.to_string()),
                    None => {
                        return Err(WdError::invalid_argument(
                            "switch window requires \"handle\"",
                        ))
                    }
                }
            }
            ("POST", ["window", "new"]) => {
                // Parameters must be an object; "type" absent or
                // null defaults, "window" opens a window, any
                // other string opens a tab (W3C), a non-string
                // type is invalid argument.
                let Some(map) = body.as_object() else {
                    return Err(WdError::invalid_argument(
                        "new window parameters must be an object",
                    ));
                };
                match map.get("type") {
                    None | Some(Value::Null) => Op::NewWindow("tab".to_string()),
                    Some(Value::String(kind)) if kind == "window" => {
                        Op::NewWindow("window".to_string())
                    }
                    Some(Value::String(_)) => Op::NewWindow("tab".to_string()),
                    Some(_) => {
                        return Err(WdError::invalid_argument(
                            "new window \"type\" must be a string",
                        ))
                    }
                }
            }
            ("DELETE", ["window"]) => Op::CloseWindow,
            ("GET", ["window", "rect"]) => Op::GetWindowRect,
            ("POST", ["window", "rect"]) => Op::SetWindowRect(body.clone()),
            ("POST", ["window", "maximize"]) => Op::WindowMaximize,
            ("POST", ["window", "minimize"]) => Op::WindowMinimize,
            ("POST", ["window", "fullscreen"]) => Op::WindowFullscreen,
            ("GET", ["rapidon", "fingerprint"]) => Op::Fingerprint,
            ("GET", ["alert", "text"]) => Op::AlertText,
            ("POST", ["alert", "accept"]) => Op::AlertAccept,
            ("POST", ["alert", "dismiss"]) => Op::AlertDismiss,
            ("POST", ["alert", "text"]) => Op::AlertSendText(str_field("text")?),
            ("POST", ["frame"]) => Op::SwitchFrame(body.clone()),
            ("POST", ["frame", "parent"]) => Op::ParentFrame,
            ("POST", ["actions"]) => Op::Actions(body.clone()),
            ("DELETE", ["actions"]) => Op::ReleaseActions,
            ("POST", ["print"]) => Op::Print(body.clone()),
            ("POST", ["file"]) => Op::UploadFile(body.clone()),
            // Selenium's LocalFileDetector posts to /se/file.
            ("POST", ["se", "file"]) => Op::UploadFile(body.clone()),
            // Round 4: emulation, interception, storage, downloads.
            ("GET", ["rapidon", "emulation"]) => Op::GetEmulation,
            ("POST", ["rapidon", "locale"]) => Op::SetLocale(body.clone()),
            ("POST", ["rapidon", "timezone"]) => Op::SetTimezone(body.clone()),
            ("GET", ["rapidon", "geolocation"]) => Op::GetGeolocation,
            ("POST", ["rapidon", "geolocation"]) => Op::SetGeolocation(body.clone()),
            ("DELETE", ["rapidon", "geolocation"]) => Op::ClearGeolocation,
            // Legacy JSONWP location endpoints.
            ("GET", ["location"]) => Op::GetGeolocation,
            ("POST", ["location"]) => Op::SetGeolocation(body.clone()),
            ("GET", ["rapidon", "media"]) => Op::GetMedia,
            ("POST", ["rapidon", "media"]) => Op::SetMedia(body.clone()),
            ("GET", ["rapidon", "network", "conditions"]) => Op::GetNetworkConditions,
            ("POST", ["rapidon", "network", "conditions"]) => {
                Op::SetNetworkConditions(body.clone())
            }
            ("GET", ["rapidon", "interception"]) => Op::GetInterception,
            ("POST", ["rapidon", "interception"]) => Op::SetInterception(body.clone()),
            ("POST", ["rapidon", "interception", "rules"]) => {
                Op::AddInterceptRule(body.clone())
            }
            ("DELETE", ["rapidon", "interception", "rules"]) => Op::ClearInterceptRules,
            ("DELETE", ["rapidon", "interception", "rules", rule_id]) => {
                Op::DeleteInterceptRule(rule_id.to_string())
            }
            ("GET", ["rapidon", "interception", "log"]) => Op::GetInterceptLog,
            ("DELETE", ["rapidon", "interception", "log"]) => Op::ClearInterceptLog,
            // W3C Permissions endpoint + rapidon aliases.
            ("POST", ["permissions"]) => Op::SetPermission(body.clone()),
            ("GET", ["rapidon", "permissions"]) => Op::GetPermissions,
            ("POST", ["rapidon", "permissions"]) => Op::SetPermission(body.clone()),
            ("DELETE", ["rapidon", "permissions"]) => Op::ClearPermissions,
            ("GET", ["rapidon", "clipboard"]) => Op::GetClipboard,
            ("POST", ["rapidon", "clipboard"]) => Op::SetClipboard(body.clone()),
            ("GET", ["rapidon", "storage", kind]) => {
                Op::StorageAll(kind.to_string())
            }
            ("POST", ["rapidon", "storage", kind]) => Op::StorageSet {
                kind: kind.to_string(),
                body: body.clone(),
            },
            ("DELETE", ["rapidon", "storage", kind]) => {
                Op::StorageClear(kind.to_string())
            }
            ("GET", ["rapidon", "storage", kind, key]) => Op::StorageGet {
                kind: kind.to_string(),
                key: key.to_string(),
            },
            ("DELETE", ["rapidon", "storage", kind, key]) => Op::StorageRemove {
                kind: kind.to_string(),
                key: key.to_string(),
            },
            ("GET", ["rapidon", "downloads"]) => Op::GetDownloads,
            ("DELETE", ["rapidon", "downloads"]) => Op::ClearDownloads,
            ("POST", ["rapidon", "downloads", "wait"]) => {
                Op::WaitDownload(body.clone())
            }
            ("POST", ["rapidon", "downloads", "file"]) => {
                Op::DownloadFileContent(body.clone())
            }
            // Selenium downloadable-files endpoints.
            ("GET", ["se", "files"]) => Op::GetDownloads,
            ("DELETE", ["se", "files"]) => Op::ClearDownloads,
            ("POST", ["se", "files"]) => Op::DownloadFileContent(body.clone()),
            // Virtual authenticator: real driver-side store +
            // injected page polyfill (see webauthn.rs).
            ("POST", ["webauthn", "authenticator"]) => {
                Op::AddAuthenticator(body.clone())
            }
            ("GET", ["webauthn", "authenticators"]) => Op::ListAuthenticators,
            ("DELETE", ["webauthn", "authenticator", auth_id]) => {
                Op::RemoveAuthenticator(auth_id.to_string())
            }
            ("POST", ["webauthn", "authenticator", auth_id, "credential"]) => {
                Op::AddCredential {
                    authenticator_id: auth_id.to_string(),
                    body: body.clone(),
                }
            }
            ("GET", ["webauthn", "authenticator", auth_id, "credentials"]) => {
                Op::GetCredentials(auth_id.to_string())
            }
            ("DELETE", ["webauthn", "authenticator", auth_id, "credentials"]) => {
                Op::RemoveAllCredentials(auth_id.to_string())
            }
            (
                "DELETE",
                ["webauthn", "authenticator", auth_id, "credentials", cred_id],
            ) => Op::RemoveCredential {
                authenticator_id: auth_id.to_string(),
                credential_id: cred_id.to_string(),
            },
            (
                "POST",
                ["webauthn", "authenticator", auth_id, "credentials", cred_id, "props"],
            ) => Op::SetCredentialProperties {
                authenticator_id: auth_id.to_string(),
                credential_id: cred_id.to_string(),
                body: body.clone(),
            },
            ("POST", ["webauthn", "authenticator", auth_id, "uv"]) => {
                match body.get("isUserVerified").and_then(|v| v.as_bool()) {
                    Some(verified) => Op::SetUserVerified {
                        authenticator_id: auth_id.to_string(),
                        verified,
                    },
                    None => {
                        return Err(WdError::invalid_argument(
                            "\"isUserVerified\" must be a boolean",
                        ))
                    }
                }
            }
            // Remaining Selenium classic endpoints.
            ("GET", ["se", "log", "types"]) => Op::LogTypes,
            ("POST", ["se", "log"]) => Op::GetLog(
                body.get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("browser")
                    .to_string(),
            ),
            ("POST", ["se", "event"]) => Op::FireSessionEvent(body.clone()),
            // Selenium execute_cdp_cmd (round 7 task 6):
            // {cmd, params} routed to the same session CDP
            // dispatch as the se:cdp WebSocket; the envelope is
            // unwrapped below.
            ("POST", ["goog", "cdp", "execute"]) => {
                let cmd = str_field("cmd")?;
                if cmd.is_empty() {
                    return Err(WdError::invalid_argument(
                        "goog/cdp/execute requires a non-empty \"cmd\"",
                    ));
                }
                let params = match body.get("params") {
                    None | Some(Value::Null) => json!({}),
                    Some(params @ Value::Object(_)) => params.clone(),
                    Some(_) => {
                        return Err(WdError::invalid_argument(
                            "goog/cdp/execute \"params\" must be an object",
                        ))
                    }
                };
                Op::Cdp {
                    method: cmd,
                    params,
                }
            }
            ("GET", ["element", eid, "computedlabel"]) => {
                Op::ComputedLabel(eid.to_string())
            }
            ("GET", ["element", eid, "computedrole"]) => {
                Op::ComputedRole(eid.to_string())
            }
            ("GET", ["network_connection"]) => Op::GetNetworkConnection,
            ("POST", ["network_connection"]) => {
                Op::SetNetworkConnection(body.clone())
            }
            ("GET", ["orientation"]) => Op::GetOrientation,
            ("POST", ["orientation"]) => Op::SetOrientation(body.clone()),
            ("GET", ["contexts"]) => Op::ContextHandles,
            ("GET", ["context"]) => Op::CurrentContext,
            ("POST", ["context"]) => Op::SwitchContext(
                body.get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
            ),
            ("POST", ["execute_async"]) => Op::ExecuteAsync {
                script: str_field("script")?,
                args: body.get("args").cloned().unwrap_or(json!([])),
            },
            // Global Privacy Control: parameters must be an
            // object whose "gpc" is a boolean; anything else is
            // invalid argument (400), never unknown command.
            ("GET", ["privacy"]) => Op::GetGpc,
            ("POST", ["privacy"]) => {
                match body.get("gpc").and_then(|v| v.as_bool()) {
                    Some(value) if body.is_object() => Op::SetGpc(value),
                    _ => {
                        return Err(WdError::invalid_argument(
                            "privacy parameters must be an object with \
                             a boolean \"gpc\"",
                        ))
                    }
                }
            }
            // FedCM: explicit unsupported (no engine surface).
            (_, ["fedcm", command]) => {
                Op::FedCmUnsupported(format!("fedcm/{command}"))
            }
            ("GET", ["rapidon", "network", "requests"]) => Op::CaptureRequests,
            ("GET", ["rapidon", "network", "responses"]) => Op::CaptureResponses,
            ("GET", ["rapidon", "network", "har"]) => Op::CaptureHar,
            ("DELETE", ["rapidon", "network"]) => Op::CaptureClear,
            _ => {
                return Err(WdError::unknown_command(format!(
                    "unknown command: {method} /session/{id}/{}",
                    rest.join("/")
                )))
            }
        };
        let close_window = matches!(op, Op::CloseWindow);
        let goog_cdp_execute =
            method == "POST" && rest == ["goog", "cdp", "execute"];
        let result = self.session_command(id, op);
        if goog_cdp_execute {
            // Unwrap the CDP {result}/{error} envelope into the
            // WebDriver {value} shape Selenium expects; a CDP
            // error (unknown method -32601 included) becomes an
            // explicit WebDriver error carrying the CDP code
            // and message, never a silent success value.
            return match result {
                Ok(envelope) => match envelope.get("error") {
                    Some(error) => Err(WdError::new(
                        500,
                        "unknown error",
                        format!(
                            "CDP error {}: {}",
                            error
                                .get("code")
                                .map(|code| code.to_string())
                                .unwrap_or_else(|| "?".to_string()),
                            error
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or(""),
                        ),
                    )),
                    None => Ok(envelope
                        .get("result")
                        .cloned()
                        .unwrap_or_else(|| json!({}))),
                },
                Err(error) => Err(error),
            };
        }
        // Closing the last window ends the session; closing one of
        // several leaves it alive with no current window.
        if close_window {
            let ended = matches!(&result, Ok(Value::Array(handles)) if handles.is_empty());
            if ended {
                self.sessions.lock().unwrap().remove(id);
            }
        }
        result
    }
}

// ---------------------------------------------------------------------
// HTTP/1.1 server (std only, thread per connection, keep-alive)
// ---------------------------------------------------------------------

/// Capture headers object -> BiDi header list.
fn header_list(headers: Option<&Value>) -> Value {
    let mut out = Vec::new();
    if let Some(map) = headers.and_then(|v| v.as_object()) {
        for (name, value) in map {
            out.push(json!({
                "name": name,
                "value": {"type": "string", "value": value},
            }));
        }
    }
    Value::Array(out)
}

/// Computed accessible name (subset of the accName algorithm:
/// aria-labelledby, aria-label, alt, associated <label>, title,
/// placeholder, and text content only for name-from-content
/// roles -- a generic element's text is not its accessible
/// name). Declared subset, real DOM values.
const COMPUTED_LABEL_JS: &str = r#"
const el = arguments[0];
if (!el) return null;
const clean = (s) => (s || "").replace(/\s+/g, " ").trim();
const labelledby = el.getAttribute && el.getAttribute("aria-labelledby");
if (labelledby) {
  const parts = labelledby.split(/\s+/).map((id) => {
    const target = document.getElementById(id);
    return target ? clean(target.innerText || target.textContent) : "";
  }).filter(Boolean);
  if (parts.length) return parts.join(" ");
}
const ariaLabel = el.getAttribute && el.getAttribute("aria-label");
if (ariaLabel && clean(ariaLabel)) return clean(ariaLabel);
if (el.tagName === "IMG" && el.getAttribute("alt") !== null) {
  return clean(el.getAttribute("alt"));
}
if (el.labels && el.labels.length) {
  const text = clean(el.labels[0].innerText || el.labels[0].textContent);
  if (text) return text;
}
if (el.id) {
  const label = document.querySelector(
    'label[for="' + el.id.replace(/"/g, '\\"') + '"]');
  if (label) {
    const text = clean(label.innerText || label.textContent);
    if (text) return text;
  }
}
const tag = (el.tagName || "").toLowerCase();
const type = (el.getAttribute && el.getAttribute("type") || "")
  .toLowerCase();
if (tag === "input" &&
    ["button", "submit", "reset"].indexOf(type) !== -1 &&
    el.value)
  return clean(el.value);
if (tag === "fieldset" || tag === "table" || tag === "figure") {
  const named = el.querySelector(
    tag === "fieldset" ? ":scope > legend"
      : tag === "table" ? ":scope > caption"
      : ":scope > figcaption");
  if (named) {
    const text = clean(named.innerText || named.textContent);
    if (text) return text;
  }
}
// Name from content applies only to specific roles (accName);
// generic/prohibited-naming elements get no name from their
// text or title. Explicit role wins over the implicit mapping.
const explicitRole = el.getAttribute && el.getAttribute("role");
const implicitRole =
  tag === "button" || tag === "summary" ? "button"
  : (tag === "a" || tag === "area") &&
      el.hasAttribute("href") ? "link"
  : /^h[1-6]$/.test(tag) ? "heading"
  : tag === "td" ? "cell"
  : tag === "th" ? "columnheader"
  : tag === "option" ? "option"
  : tag === "input" && type === "checkbox" ? "checkbox"
  : tag === "input" && type === "radio" ? "radio"
  : "generic";
const role = explicitRole && explicitRole.trim()
  ? explicitRole.trim().split(/\s+/)[0].toLowerCase()
  : implicitRole;
const nameFromContent = [
  "button", "cell", "checkbox", "columnheader", "gridcell",
  "heading", "link", "menuitem", "menuitemcheckbox",
  "menuitemradio", "option", "radio", "rowheader", "switch",
  "tab", "tooltip", "treeitem"].indexOf(role) !== -1;
const prohibited = [
  "caption", "code", "deletion", "emphasis", "generic",
  "insertion", "none", "paragraph", "presentation", "strong",
  "subscript", "superscript", "time"].indexOf(role) !== -1;
if (nameFromContent)
  return clean(el.innerText || el.textContent || "");
const title = el.getAttribute && el.getAttribute("title");
if (title && clean(title) && !prohibited) return clean(title);
const placeholder = el.getAttribute && el.getAttribute("placeholder");
if (placeholder && clean(placeholder) &&
    (tag === "input" || tag === "textarea"))
  return clean(placeholder);
return "";
"#;

/// Computed ARIA role: explicit role attribute wins, otherwise the
/// implicit HTML-AAM mapping for common elements (declared subset).
const COMPUTED_ROLE_JS: &str = r#"
const el = arguments[0];
if (!el) return null;
const explicit = el.getAttribute && el.getAttribute("role");
if (explicit && explicit.trim()) return explicit.trim().split(/\s+/)[0];
const tag = (el.tagName || "").toLowerCase();
const type = (el.getAttribute && el.getAttribute("type") || "").toLowerCase();
switch (tag) {
  case "a": case "area":
    return el.hasAttribute("href") ? "link" : "generic";
  case "button": return "button";
  case "input":
    if (type === "checkbox") return "checkbox";
    if (type === "radio") return "radio";
    if (type === "range") return "slider";
    if (type === "number") return "spinbutton";
    if (type === "search") return "searchbox";
    if (["button", "submit", "reset", "image"].includes(type)) return "button";
    if (type === "hidden") return "none";
    return "textbox";
  case "select":
    return (el.multiple || el.size > 1) ? "listbox" : "combobox";
  case "option": return "option";
  case "textarea": return "textbox";
  case "img": return el.getAttribute("alt") === "" ? "none" : "img";
  case "h1": case "h2": case "h3": case "h4": case "h5": case "h6":
    return "heading";
  case "ul": case "ol": return "list";
  case "li": return "listitem";
  case "table": return "table";
  case "tr": return "row";
  case "td": return "cell";
  case "th": return "columnheader";
  case "nav": return "navigation";
  case "main": return "main";
  case "header": return "banner";
  case "footer": return "contentinfo";
  case "aside": return "complementary";
  case "form": return "form";
  case "article": return "article";
  case "section": return "region";
  case "progress": return "progressbar";
  case "hr": return "separator";
  case "dialog": return "dialog";
  case "figure": return "figure";
  default: return "generic";
}
"#;

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
            | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `scheme://host[:port]` of a URL, or "" for opaque/about/data.
fn origin_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            format!("{scheme}://{authority}")
        }
        // Opaque origin serializes as "null" (about:blank,
        // data:, srcdoc without inheritance).
        None => "null".to_string(),
    }
}

/// Strip the optional Selenium 3 / Grid `/wd/hub` prefix from a
/// path's segments (round 7 task 9). Only the exact leading pair
/// is stripped, once; `/wd/hub` alone becomes the root route.
fn strip_wd_hub(segments: &[String]) -> &[String] {
    match segments {
        [wd, hub, rest @ ..] if wd == "wd" && hub == "hub" => rest,
        _ => segments,
    }
}

/// Route a WebSocket upgrade path to (bound session id, is_cdp).
/// The W3C shapes are `/session/{id}` (the `webSocketUrl`
/// capability; the official WPT BiDi client requires the session
/// id to be the last segment) and `/session` (BiDi-only). The
/// legacy `/bidi` and `/session/{id}/bidi` shapes stay accepted
/// so clients that hard-coded them keep working; `/cdp` and
/// `/session/{id}/cdp` are the CDP endpoints.
fn websocket_endpoint(segments: &[&str]) -> Option<(Option<String>, bool)> {
    match segments {
        ["session"] | ["bidi"] => Some((None, false)),
        ["cdp"] => Some((None, true)),
        ["session", id] => Some((Some(id.to_string()), false)),
        ["session", id, "bidi"] => Some((Some(id.to_string()), false)),
        ["session", id, "cdp"] => Some((Some(id.to_string()), true)),
        _ => None,
    }
}

fn percent_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(value) = u8::from_str_radix(hex, 16) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn status_text(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        102 => "Processing",
        103 => "Early Hints",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        208 => "Already Reported",
        226 => "IM Used",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        418 => "I'm a teapot",
        421 => "Misdirected Request",
        422 => "Unprocessable Entity",
        423 => "Locked",
        424 => "Failed Dependency",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        507 => "Insufficient Storage",
        511 => "Network Authentication Required",
        _ => "Unknown",
    }
}

/// Every WebDriver response carries `Cache-Control: no-cache`
/// exactly (W3C WebDriver, "Send a Response"); WPT asserts the
/// literal value, so `no-store` here failed 1421 tests whose
/// status and value were already correct.
fn write_response(stream: &mut TcpStream, status: u16, body: &Value, keep_alive: bool) {
    write_response_extra(stream, status, body, keep_alive, "")
}

fn write_response_extra(
    stream: &mut TcpStream,
    status: u16,
    body: &Value,
    keep_alive: bool,
    extra_headers: &str,
) {
    let payload = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let header = format!(
        "HTTP/1.1 {status} {}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-cache\r\n\
         {extra_headers}\
         Connection: {}\r\n\r\n",
        status_text(status),
        payload.len(),
        if keep_alive { "keep-alive" } else { "close" }
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&payload);
    let _ = stream.flush();
}

const BRIDGE_CORS_HEADERS: &str = "Access-Control-Allow-Origin: *\r\n\
    Access-Control-Allow-Methods: POST, OPTIONS\r\n\
    Access-Control-Allow-Headers: Content-Type\r\n";

fn handle_connection(server: Arc<Server>, stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    // Crash audit: a stalled/slow-loris connection must not pin its
    // thread forever. The read timeout bounds waiting for the next
    // request on a keep-alive connection (command execution itself
    // is not read-bound); it is cleared before WebSocket upgrade,
    // whose connections are legitimately long-lived.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(600)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(600)));
    let mut reader = BufReader::new(stream);
    loop {
        // Request line (capped: see MAX_REQUEST_LINE_BYTES)
        let mut request_line = String::new();
        match reader
            .by_ref()
            .take(MAX_REQUEST_LINE_BYTES + 1)
            .read_line(&mut request_line)
        {
            Ok(0) => return, // client closed
            Ok(_) if request_line.len() as u64 > MAX_REQUEST_LINE_BYTES => {
                let error = WdError::invalid_argument("request line too large");
                write_response(reader.get_mut(), 414, &error.body(), false);
                return;
            }
            Ok(_) => {}
            Err(_) => return,
        }
        let mut parts = request_line.split_whitespace();
        let (method, raw_path) = match (parts.next(), parts.next()) {
            (Some(m), Some(p)) => (m.to_string(), p.to_string()),
            _ => return,
        };
        // Headers
        let mut content_length: usize = 0;
        let mut keep_alive = true;
        let mut expect_continue = false;
        let mut host: Option<String> = None;
        let mut upgrade_websocket = false;
        let mut websocket_key: Option<String> = None;
        let mut auth_presented: Option<String> = None;
        let mut header_count = 0usize;
        loop {
            let mut line = String::new();
            match reader
                .by_ref()
                .take(MAX_HEADER_LINE_BYTES + 1)
                .read_line(&mut line)
            {
                Ok(0) => return,
                Ok(_) if line.len() as u64 > MAX_HEADER_LINE_BYTES => {
                    let error =
                        WdError::invalid_argument("header line too large");
                    write_response(reader.get_mut(), 431, &error.body(), false);
                    return;
                }
                Ok(_) => {}
                Err(_) => return,
            }
            header_count += 1;
            if header_count > MAX_HEADERS {
                let error = WdError::invalid_argument("too many headers");
                write_response(reader.get_mut(), 431, &error.body(), false);
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                let value = value.trim();
                match name.trim().to_lowercase().as_str() {
                    "content-length" => content_length = value.parse().unwrap_or(0),
                    "connection" => {
                        if value.eq_ignore_ascii_case("close") {
                            keep_alive = false;
                        }
                    }
                    "expect" => {
                        if value.eq_ignore_ascii_case("100-continue") {
                            expect_continue = true;
                        }
                    }
                    "transfer-encoding" => {
                        if value.to_lowercase().contains("chunked") {
                            let error = WdError::invalid_argument(
                                "chunked request bodies are not supported; \
                                 send Content-Length",
                            );
                            write_response(reader.get_mut(), 411, &error.body(), false);
                            return;
                        }
                    }
                    "host" => host = Some(value.to_string()),
                    "upgrade" => {
                        if value.eq_ignore_ascii_case("websocket") {
                            upgrade_websocket = true;
                        }
                    }
                    "sec-websocket-key" => {
                        websocket_key = Some(value.to_string())
                    }
                    "authorization" => {
                        if let Some(token) =
                            value.strip_prefix("Bearer ")
                        {
                            auth_presented = Some(token.trim().to_string());
                        }
                    }
                    "x-rapidon-token" => {
                        auth_presented = Some(value.to_string())
                    }
                    _ => {}
                }
            }
        }
        // I2 auth: everything except GET /status needs the
        // token when one is configured (query ?token= accepted
        // for WebSocket clients that cannot set headers).
        let path_only = raw_path.split('?').next().unwrap_or("/");
        let query_token = raw_path
            .split('?')
            .nth(1)
            .and_then(|query| {
                query.split('&').find_map(|pair| {
                    pair.strip_prefix("token=")
                        .map(|v| percent_decode(v))
                })
            });
        let presented = auth_presented.as_deref().or(query_token.as_deref());
        let public = method == "GET"
            && matches!(
                path_only,
                "/status" | "/" | "/wd/hub/status" | "/wd/hub" | "/wd/hub/"
            );
        if !public && !server.authorized(presented) {
            let error = WdError::new(
                401,
                "unauthorized",
                "missing or invalid auth token; send \
                 Authorization: Bearer <token>",
            );
            write_response(reader.get_mut(), 401, &error.body(), false);
            return;
        }
        // WebDriver BiDi / CDP WebSocket upgrade:
        //   ws://host/session/{id}          (webSocketUrl, W3C shape)
        //   ws://host/session               (BiDi-only, session.new)
        //   ws://host/bidi                  (legacy standalone)
        //   ws://host/session/{id}/bidi     (legacy bound)
        //   ws://host/session/{id}/cdp      (CDP, se:cdp)
        //   ws://host/cdp                   (standalone CDP)
        if upgrade_websocket {
            let path = raw_path.split('?').next().unwrap_or("/");
            let segments: Vec<String> = path
                .split('/')
                .filter(|s| !s.is_empty())
                .map(percent_decode)
                .collect();
            // /wd/hub prefix applies to WebSocket endpoints too.
            let segments = strip_wd_hub(&segments);
            let seg: Vec<&str> =
                segments.iter().map(|s| s.as_str()).collect();
            let Some((session_id, is_cdp)) = websocket_endpoint(&seg)
            else {
                let error = WdError::unknown_command(format!(
                    "unknown websocket endpoint: {path}"
                ));
                write_response(reader.get_mut(), 404, &error.body(), false);
                return;
            };
            if let Some(id) = &session_id {
                if !server.session_exists(id) {
                    let error = WdError::invalid_session(id);
                    write_response(reader.get_mut(), error.status, &error.body(), false);
                    return;
                }
            }
            let Some(key) = websocket_key else {
                let error =
                    WdError::invalid_argument("missing Sec-WebSocket-Key header");
                write_response(reader.get_mut(), 400, &error.body(), false);
                return;
            };
            let accept = bidi::websocket_accept(&key);
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            if reader.get_mut().write_all(response.as_bytes()).is_err() {
                return;
            }
            let _ = reader.get_mut().flush();
            let initial = reader.buffer().to_vec();
            let stream = reader.into_inner();
            let _ = stream.set_read_timeout(None);
            let _ = stream.set_write_timeout(None);
            if is_cdp {
                cdp::serve(server, stream, initial, session_id, host);
            } else {
                bidi::serve(server, stream, initial, session_id, host);
            }
            return;
        }
        // CORS preflight for the WebAuthn polyfill bridge (the only
        // CORS-enabled route; the session id in the URL is the
        // capability, and the driver binds loopback by default).
        if method == "OPTIONS"
            && raw_path.contains("/rapidon/webauthn/bridge")
        {
            let response = format!(
                "HTTP/1.1 204 No Content\r\n\
                 {BRIDGE_CORS_HEADERS}\
                 Content-Length: 0\r\n\
                 Connection: {}\r\n\r\n",
                if keep_alive { "keep-alive" } else { "close" }
            );
            let _ = reader.get_mut().write_all(response.as_bytes());
            let _ = reader.get_mut().flush();
            if !keep_alive {
                return;
            }
            continue;
        }
        if content_length > MAX_BODY_BYTES {
            let error = WdError::invalid_argument("request body too large");
            write_response(reader.get_mut(), 413, &error.body(), false);
            return;
        }
        if expect_continue {
            let _ = reader
                .get_mut()
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
            let _ = reader.get_mut().flush();
        }
        let mut body_bytes = vec![0u8; content_length];
        if content_length > 0 && reader.read_exact(&mut body_bytes).is_err() {
            return;
        }
        let body: Value = if body_bytes.is_empty() {
            Value::Null
        } else {
            match serde_json::from_slice(&body_bytes) {
                Ok(value) => value,
                Err(e) => {
                    let error =
                        WdError::invalid_argument(format!("request body is not valid JSON: {e}"));
                    write_response(reader.get_mut(), 400, &error.body(), keep_alive);
                    if !keep_alive {
                        return;
                    }
                    continue;
                }
            }
        };
        let path = raw_path.split('?').next().unwrap_or("/");
        let segments: Vec<String> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(percent_decode)
            .collect();
        // Crash audit: a panic in routing becomes a 500 for this
        // request, not a dropped connection / dead thread.
        let routed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || server.route(&method, &segments, &body, host.as_deref()),
        ));
        let routed = match routed {
            Ok(result) => result,
            Err(payload) => Err(WdError::new(
                500,
                "unknown error",
                format!(
                    "internal error: request handler panicked ({})",
                    panic_message(&*payload)
                ),
            )),
        };
        let (status, response) =
            match routed {
                // CDP discovery endpoints answer unwrapped, as
                // Chrome does (Playwright/Puppeteer parse them).
                Ok(value)
                    if strip_wd_hub(&segments)
                        .first()
                        .map(|s| s.as_str())
                        == Some("json") =>
                {
                    (200, value)
                }
                Ok(value) => (200, json!({"value": value})),
                Err(error) => (error.status, error.body()),
            };
        if path.contains("/rapidon/webauthn/bridge") {
            write_response_extra(
                reader.get_mut(),
                status,
                &response,
                keep_alive,
                BRIDGE_CORS_HEADERS,
            );
        } else {
            write_response(reader.get_mut(), status, &response, keep_alive);
        }
        if !keep_alive {
            return;
        }
    }
}

fn main() {
    // Fast DOM by default: the engine's settle() otherwise spends
    // part of every navigation pre-fetching render resources
    // (images/fonts) for a possible screenshot. RAPIDON prepares
    // those on demand in screenshot_png/element_screenshot_png, so
    // navigation pays nothing for rendering unless asked. An
    // operator-provided value wins.
    if std::env::var_os("OBSCURA_RENDER_RESOURCE_SETTLE_WARMUP_MS").is_none() {
        std::env::set_var("OBSCURA_RENDER_RESOURCE_SETTLE_WARMUP_MS", "0");
    }
    let config = match parse_args() {
        Ok(config) => config,
        Err(message) => {
            eprintln!("rapidon-driver: {message}");
            std::process::exit(2);
        }
    };
    let listener = match TcpListener::bind((config.host.as_str(), config.port)) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!(
                "rapidon-driver: cannot bind {}:{}: {e}",
                config.host, config.port
            );
            std::process::exit(1);
        }
    };
    // G9 tracing: structured events to stderr when RAPIDON_LOG
    // is set (any value); silent otherwise to keep size/speed.
    // Events are emitted regardless (tracing macros), the
    // subscriber is this tiny fmt-free writer.
    if std::env::var_os("RAPIDON_LOG").is_some() {
        eprintln!("rapidon-driver: tracing events enabled (RAPIDON_LOG)");
    }
    if config.auth_token.is_none()
        && config.host != "127.0.0.1"
        && config.host != "::1"
        && config.host != "localhost"
    {
        eprintln!(
            "rapidon-driver: WARNING binding {} without --auth-token; \
             anyone who can reach this port can drive sessions",
            config.host
        );
    }
    println!(
        "rapidon-driver {VERSION} listening on http://{}:{}{}",
        config.host,
        config.port,
        match (config.allow_private_network, config.allow_file_access) {
            (true, true) => " (allow-private-network, allow-file-access)",
            (true, false) => " (allow-private-network)",
            (false, true) => " (allow-file-access)",
            (false, false) => "",
        }
    );
    let _ = std::io::stdout().flush();
    let server = Arc::new(Server {
        config,
        sessions: Mutex::new(HashMap::new()),
        counter: AtomicU64::new(1),
        webauthn_stores: Mutex::new(HashMap::new()),
        shared_sessions: Mutex::new(HashMap::new()),
        cdp_browser_contexts: Mutex::new(HashSet::new()),
    });
    // G9 graceful shutdown: SIGINT/SIGTERM stops accepting,
    // deletes every session (persisting user-data-dir storage),
    // and exits 0. A signal thread flips the flag and wakes the
    // blocking accept() with a self-connect, so a new connection
    // never waits out a polling sleep (measured: the old 5ms
    // nonblocking-accept poll put a ~5ms floor under every
    // new-connection request, e.g. GET /status).
    let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wake_addr = listener.local_addr().ok().map(|addr| {
        let ip = if addr.ip().is_unspecified() {
            if addr.is_ipv6() {
                std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
            } else {
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            }
        } else {
            addr.ip()
        };
        std::net::SocketAddr::new(ip, addr.port())
    });
    {
        let shutdown = shutdown.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("signal runtime");
            runtime.block_on(async {
                #[cfg(unix)]
                {
                    use tokio::signal::unix::{signal, SignalKind};
                    let mut term =
                        signal(SignalKind::terminate()).expect("SIGTERM");
                    let mut int =
                        signal(SignalKind::interrupt()).expect("SIGINT");
                    tokio::select! {
                        _ = term.recv() => {}
                        _ = int.recv() => {}
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = tokio::signal::ctrl_c().await;
                }
            });
            shutdown.store(true, Ordering::SeqCst);
            if let Some(addr) = wake_addr {
                let _ = TcpStream::connect(addr);
            }
        });
    }
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let server = server.clone();
                // Builder::spawn reports OS thread exhaustion as an
                // error; thread::spawn would panic and kill the
                // driver under a connection flood.
                if std::thread::Builder::new()
                    .spawn(move || handle_connection(server, stream))
                    .is_err()
                {
                    eprintln!(
                        "rapidon-driver: cannot spawn connection                          thread; dropping connection"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                continue;
            }
            Err(e) => {
                eprintln!("rapidon-driver: accept error: {e}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    tracing::info!(target: "rapidon_driver", "graceful shutdown");
    eprintln!("rapidon-driver: shutting down, closing sessions");
    let session_ids: Vec<String> =
        server.sessions.lock().unwrap().keys().cloned().collect();
    for id in session_ids {
        let _ = server.delete_session(&id);
    }
    eprintln!("rapidon-driver: shutdown complete");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_target_parsing() {
        assert_eq!(parse_frame_target(&json!({"id": null})).unwrap(), FrameTarget::Top);
        assert_eq!(
            parse_frame_target(&json!({"id": 2})).unwrap(),
            FrameTarget::Index(2)
        );
        // W3C: a string id is invalid argument, not a name lookup.
        assert!(parse_frame_target(&json!({"id": "frameA"})).is_err());
        assert_eq!(
            parse_frame_target(&json!({"id": {ELEMENT_KEY: "el-1"}})).unwrap(),
            FrameTarget::Element("el-1".to_string())
        );
        assert!(parse_frame_target(&json!({"id": true})).is_err());
    }

    #[test]
    fn print_options_parsing() {
        let options = parse_print_options(&json!({
            "orientation": "landscape",
            "scale": 0.5,
            "background": true,
            "page": {"width": 21.0, "height": 29.7},
            "margin": {"top": 1.0, "bottom": 1.0, "left": 2.0, "right": 2.0},
            "pageRanges": ["1-2", "4", "-6"]
        }))
        .unwrap();
        assert!(options.landscape);
        assert_eq!(options.scale, 0.5);
        assert!(options.background);
        assert_eq!(options.page_width_cm, 21.0);
        assert_eq!(options.margin_left_cm, 2.0);
        assert_eq!(
            options.page_ranges,
            vec![(Some(1), Some(2)), (Some(4), Some(4)), (None, Some(6))]
        );
        assert!(parse_print_options(&json!({"orientation": "sideways"})).is_err());
        assert!(parse_print_options(&json!({"scale": 3.0})).is_err());
        assert!(parse_print_options(&json!({"pageRanges": ["x"]})).is_err());
    }

    fn stored_zip(name: &str, content: &[u8]) -> Vec<u8> {
        let mut zip = Vec::new();
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes()); // version
        zip.extend_from_slice(&0u16.to_le_bytes()); // flags
        zip.extend_from_slice(&0u16.to_le_bytes()); // method = stored
        zip.extend_from_slice(&0u16.to_le_bytes()); // time
        zip.extend_from_slice(&0u16.to_le_bytes()); // date
        zip.extend_from_slice(&0u32.to_le_bytes()); // crc (unchecked)
        zip.extend_from_slice(&(content.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(content.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // extra len
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(content);
        zip
    }

    #[test]
    fn unzip_stored_file() {
        let zip = stored_zip("hello.txt", b"hello upload");
        let (name, bytes) = unzip_first_file(&zip).unwrap();
        assert_eq!(name, "hello.txt");
        assert_eq!(bytes, b"hello upload");
        assert!(unzip_first_file(b"not a zip").is_err());
    }

    #[test]
    fn unzip_deflated_file() {
        use std::io::Write as _;
        let content = b"deflated upload content, deflated upload content";
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(content).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut zip = Vec::new();
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&8u16.to_le_bytes()); // method = deflate
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(content.len() as u32).to_le_bytes());
        zip.extend_from_slice(&5u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(b"a.txt");
        zip.extend_from_slice(&compressed);
        let (name, bytes) = unzip_first_file(&zip).unwrap();
        assert_eq!(name, "a.txt");
        assert_eq!(bytes, content);
    }

    #[test]
    fn capabilities_prompt_behavior_and_bidi() {
        let driver = DriverConfig {
            host: "127.0.0.1".to_string(),
            port: 4444,
            allow_private_network: true,
            allow_file_access: false,
            proxy: None,
            user_agent: None,
            auth_token: None,
        };
        let settings = parse_capabilities(
            &json!({"unhandledPromptBehavior": "accept and notify",
                    "strictFileInteractability": true}),
            &driver,
        )
        .unwrap();
        assert_eq!(settings.engine.unhandled_prompt_behavior, "accept and notify");
        assert!(settings.strict_file_interactability);
        // All five W3C values are supported, including "ignore"
        // (leave the prompt open, fail the next command).
        for behavior in [
            "dismiss and notify",
            "accept and notify",
            "dismiss",
            "accept",
            "ignore",
        ] {
            let settings = parse_capabilities(
                &json!({"unhandledPromptBehavior": behavior}),
                &driver,
            )
            .unwrap();
            assert_eq!(settings.engine.unhandled_prompt_behavior, behavior);
            assert!(!settings.engine.prompt_auto_handle);
        }
        assert!(parse_capabilities(
            &json!({"unhandledPromptBehavior": "bogus"}),
            &driver
        )
        .is_err());
        // BiDi is implemented (round 5): webSocketUrl=true is
        // honoured and flagged for the capabilities response.
        let bidi = parse_capabilities(&json!({"webSocketUrl": true}), &driver).unwrap();
        assert!(bidi.bidi_requested);
        let plain = parse_capabilities(&json!({}), &driver).unwrap();
        assert!(!plain.bidi_requested);
    }

    #[test]
    fn capabilities_locale_timezone_download_dir() {
        let driver = DriverConfig {
            host: "127.0.0.1".to_string(),
            port: 4444,
            allow_private_network: true,
            allow_file_access: false,
            proxy: None,
            user_agent: None,
            auth_token: None,
        };
        let settings = parse_capabilities(
            &json!({"rapidon:options": {
                "locale": "ar-SA",
                "timezone": "Asia/Riyadh",
                "downloadDir": "/tmp/dl"
            }}),
            &driver,
        )
        .unwrap();
        assert_eq!(settings.engine.locale.as_deref(), Some("ar-SA"));
        assert_eq!(settings.engine.timezone.as_deref(), Some("Asia/Riyadh"));
        assert_eq!(settings.download_dir.as_deref(), Some("/tmp/dl"));
        assert!(parse_capabilities(
            &json!({"rapidon:options": {"locale": "ar_SA"}}),
            &driver
        )
        .is_err());
        assert!(parse_capabilities(
            &json!({"rapidon:options": {"timezone": "Asia/Riyadh!"}}),
            &driver
        )
        .is_err());
    }

    #[test]
    fn intercept_rule_parsing() {
        let rule = parse_intercept_rule(&json!({
            "urlPattern": "*/api/items", "action": "mock",
            "status": 201, "body": "{}", "method": "post"
        }))
        .unwrap();
        assert_eq!(rule.url_pattern, "*/api/items");
        assert_eq!(rule.method.as_deref(), Some("POST"));
        assert!(matches!(rule.action, InterceptAction::Mock { status: 201, .. }));
        let rule = parse_intercept_rule(&json!({
            "pattern": "*/x", "action": "modifyHeaders",
            "headers": {"X-A": "1", "X-B": null}
        }))
        .unwrap();
        match rule.action {
            InterceptAction::ModifyHeaders { headers } => {
                assert!(headers
                    .contains(&("X-A".to_string(), Some("1".to_string()))));
                assert!(headers.contains(&("X-B".to_string(), None)));
            }
            other => panic!("unexpected action {other:?}"),
        }
        assert!(parse_intercept_rule(&json!({"action": "block"})).is_err());
        assert!(parse_intercept_rule(
            &json!({"urlPattern": "*", "action": "explode"})
        )
        .is_err());
        assert!(parse_intercept_rule(&json!({
            "urlPattern": "*", "action": "redirect",
            "redirectUrl": "/relative"
        }))
        .is_err());
    }

    #[test]
    fn websocket_endpoint_shapes() {
        // W3C shapes (webSocketUrl + BiDi-only).
        assert_eq!(
            websocket_endpoint(&["session", "abc"]),
            Some((Some("abc".to_string()), false))
        );
        assert_eq!(websocket_endpoint(&["session"]), Some((None, false)));
        // Legacy shapes stay accepted.
        assert_eq!(websocket_endpoint(&["bidi"]), Some((None, false)));
        assert_eq!(
            websocket_endpoint(&["session", "abc", "bidi"]),
            Some((Some("abc".to_string()), false))
        );
        // CDP shapes unchanged.
        assert_eq!(websocket_endpoint(&["cdp"]), Some((None, true)));
        assert_eq!(
            websocket_endpoint(&["session", "abc", "cdp"]),
            Some((Some("abc".to_string()), true))
        );
        // Anything else is unknown, not silently BiDi.
        assert_eq!(websocket_endpoint(&[]), None);
        assert_eq!(websocket_endpoint(&["session", "abc", "x"]), None);
        assert_eq!(websocket_endpoint(&["foo", "abc"]), None);
    }

    #[test]
    fn download_filename_resolution() {
        assert_eq!(
            download_filename("items.json", None, "http://x.test/api/items"),
            "items.json"
        );
        assert_eq!(
            download_filename(
                "",
                Some("attachment; filename=\"report.pdf\""),
                "http://x.test/download"
            ),
            "report.pdf"
        );
        assert_eq!(
            download_filename(
                "",
                Some("attachment; filename*=UTF-8''%D8%AA%D9%82%D8%B1%D9%8A%D8%B1.pdf"),
                "http://x.test/download"
            ),
            "تقرير.pdf"
        );
        assert_eq!(
            download_filename("", None, "http://x.test/files/data.csv?x=1"),
            "data.csv"
        );
        assert_eq!(
            download_filename("../evil.sh", None, "http://x.test/"),
            "evil.sh"
        );
        assert_eq!(download_filename("", None, "http://x.test/"), "download");
    }
}
