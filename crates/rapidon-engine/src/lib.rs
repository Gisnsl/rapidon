//! RAPIDON Engine Adapter.
//!
//! RAPIDON's own Browser/Page/Element API over the vendored Obscura
//! engine (`vendor/obscura`, Apache-2.0). Everything above this crate
//! (the WebDriver server, and later the C ABI / PyO3 bindings) talks to
//! these types only, so the engine can be swapped or upgraded without
//! touching the protocol layers.
//!
//! Honest limits of this adapter, by construction:
//! - Element handles are references registered in the live page
//!   (`window.__rapidon_elements`). After a navigation the registry is
//!   gone and old handles report *stale element reference* — real
//!   staleness, not a cached snapshot. Ids are seeded from a Rust-side
//!   monotonic counter so a handle from a previous document can never
//!   alias an element in the next one. A handle also belongs to the
//!   frame it was found in; using it while another frame is current
//!   reports stale, as in W3C WebDriver.
//! - Locator strategies run as JavaScript in the current frame's
//!   realm: CSS via `querySelectorAll`, XPath via `document.evaluate`
//!   (snapshot, element nodes only), id/name/class/tag via DOM
//!   traversal, link text by comparing normalized anchor text. Frame
//!   switching (index/name/id/element, parent, top) evaluates in the
//!   child frame's own realm via the engine, so cross-origin child
//!   frames of the top page are addressable too. Open shadow roots
//!   are searchable through the shadow-root endpoints; closed shadow
//!   roots are not (the engine does not expose them, like a browser).
//! - Element click and the Actions API dispatch pointer/mouse/key/
//!   wheel events at coordinates with hit testing
//!   (`elementFromPoint`), enter/leave transitions, focus changes,
//!   HTML5 drag-and-drop events and click activation (checkbox
//!   toggle, link navigation, form submit). Events originating from
//!   the driver are marked trusted through the engine's own input
//!   layer (`__obscura_markTrusted` + `__obscura_dispatchDomEvent`,
//!   the same mechanism its CDP Input domain uses), so page handlers
//!   see `isTrusted === true`; events the page itself dispatches
//!   stay untrusted (the engine demotes author dispatch). There is
//!   still no synthetic OS input.
//! - Dialogs: `alert`/`confirm`/`prompt` are real modal dialogs
//!   (round 5): a synchronous host op freezes page JS until the
//!   dialog is resolved through the shared [`DialogHandle`], which
//!   is usable from any thread. Classic `unhandledPromptBehavior`
//!   is applied by the driver at the next command, not at open
//!   time; only a BiDi `userPromptHandler` accept/dismiss
//!   auto-handles at open. Driver alert endpoints must
//!   use the handle off the session thread, which is the thread
//!   blocked in page JS. `window.open`
//!   and `target=_blank`/named-target clicks are queued by the
//!   preload and turned into real new pages (windows) by the driver
//!   after the current command; the returned WindowProxy is wired
//!   back to that real window (closed/focus/close/postMessage/
//!   location/document.write through driver-drained queues).
//! - Network capture is fed by the engine's passive request/response
//!   callbacks into `rapidon-capture`'s `CaptureStore`, including
//!   exact request bodies (round 5; `body: null` only where the
//!   producer genuinely does not know it) and live WebSocket
//!   open/message/close events from the real socket client. The
//!   HTTP version is still not exposed (`httpVersion: ""`) rather
//!   than invented.
//! - `Page` is not `Send` (the engine's V8 runtime is thread-affine).
//!   Owners must keep a page on one thread — `rapidon-driver` gives
//!   every session a dedicated thread. No `unsafe` is used to dodge
//!   this.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use obscura_browser::{BrowserContext, Page as ObscuraPage, WaitUntil};
pub use obscura_browser::InterceptResolution;
pub use rapidon_capture::NameValue;
use obscura_net::{
    CookieInfo, RequestInfo, Response as EngineResponse, WebSocketEventInfo,
};
use rapidon_capture::{
    CaptureConfig, CaptureStore, ExchangeMeta, Initiator,
    ResourceType as CaptureResourceType, Timings, WebSocketEvent,
    WebSocketMessageType,
};

/// Redact proxy credentials for logs/errors/capabilities (I4):
/// `http://user:pass@host:8080` -> `http://***@host:8080`.
/// Anything unparseable is returned without userinfo if it has an
/// `@`, else unchanged (it carries no credentials then).
pub fn redact_proxy_url(proxy: &str) -> String {
    if let Some((scheme, rest)) = proxy.split_once("://") {
        if let Some((_, host)) = rest.rsplit_once('@') {
            return format!("{scheme}://***@{host}");
        }
        return proxy.to_string();
    }
    match proxy.rsplit_once('@') {
        Some((_, host)) => format!("***@{host}"),
        None => proxy.to_string(),
    }
}
use rapidon_network::{ExchangeRecord, RecordedRequest, RecordedResponse};
use serde_json::{json, Value};

/// W3C WebDriver element reference key, also used inside JS results.
pub const ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";
/// W3C WebDriver shadow root reference key.
pub const SHADOW_KEY: &str = "shadow-6066-11e4-a52e-4f735466cecf";
/// W3C WebDriver window reference key.
pub const WINDOW_KEY: &str = "window-fcc6-11e5-b4f8-330a88ab9d7f";
/// W3C WebDriver frame reference key.
pub const FRAME_KEY: &str = "frame-075b-4da1-b6ba-e579c2d3230a";

/// One live child browsing context of a page (iframe/frame/
/// object/embed). `context_id` is stable across navigations of
/// the frame document; `frame_id` names the current realm and
/// changes per document. Context 0 is the top-level page.
#[derive(Debug, Clone)]
pub struct FrameContextInfo {
    pub context_id: u32,
    pub parent_context_id: u32,
    pub frame_id: Option<u32>,
    pub name: String,
    pub url: String,
    pub planned_navigation: bool,
    pub planned_url: String,
}

/// Per-session emulation state shared by every window of one browser
/// (locale/timezone, geolocation, permissions, clipboard, media,
/// offline). The preload script embeds a snapshot of this state in
/// every new document; live changes are pushed into open documents
/// with `__rapidon_apply_emulation`. One `Arc` per `Browser`, so
/// sessions never leak emulation into each other.
#[derive(Debug, Clone)]
pub struct EmulationState {
    pub locale: Option<String>,
    pub timezone: Option<String>,
    pub geolocation: Option<Geolocation>,
    pub permissions: HashMap<String, String>,
    /// Per-origin permission states (round 100%, C1: BiDi
    /// permissions.setPermission with an origin), keyed
    /// "origin\nname"; wins over the session-wide map.
    pub permissions_by_origin: HashMap<String, String>,
    pub clipboard_text: String,
    pub clipboard_version: u64,
    pub dark_color_scheme: bool,
    pub reduced_motion: bool,
    pub offline: bool,
    /// CDP Emulation.setTouchEmulationEnabled (round 5k):
    /// `None` = engine default, `Some(n)` = navigator.maxTouchPoints.
    pub touch_points: Option<u32>,
    /// BiDi network.setCacheBehavior bypass / CDP
    /// Network.setCacheDisabled (round 5k).
    pub cache_bypass: bool,
    /// BiDi browsingContext.setBypassCSP (round 5k).
    pub bypass_csp: bool,
    /// CDP Network.setBypassServiceWorker (round 5k).
    pub bypass_service_worker: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Geolocation {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: f64,
    pub altitude: Option<f64>,
}

impl Default for EmulationState {
    fn default() -> Self {
        Self {
            locale: None,
            timezone: None,
            geolocation: None,
            permissions: HashMap::new(),
            permissions_by_origin: HashMap::new(),
            clipboard_text: String::new(),
            clipboard_version: 0,
            dark_color_scheme: false,
            reduced_motion: false,
            offline: false,
            touch_points: None,
            cache_bypass: false,
            bypass_csp: false,
            bypass_service_worker: false,
        }
    }
}

impl EmulationState {
    pub fn snapshot_json(&self) -> Value {
        json!({
            "locale": self.locale,
            "timezone": self.timezone,
            "geolocation": self.geolocation.map(|g| json!({
                "latitude": g.latitude,
                "longitude": g.longitude,
                "accuracy": g.accuracy,
                "altitude": g.altitude,
            })),
            "permissions": self.permissions,
            "permissionsByOrigin": self.permissions_by_origin,
            "clipboardText": self.clipboard_text,
            "darkColorScheme": self.dark_color_scheme,
            "reducedMotion": self.reduced_motion,
            "offline": self.offline,
            "touchPoints": self.touch_points,
            "cacheBypass": self.cache_bypass,
            "bypassCSP": self.bypass_csp,
            "bypassServiceWorker": self.bypass_service_worker,
        })
    }

    pub fn to_json(&self) -> Value {
        let mut value = self.snapshot_json();
        value["clipboardVersion"] = json!(self.clipboard_version);
        value
    }
}

/// Validate a BCP-47-ish locale tag (`ar-SA`, `en`, `zh-Hans-CN`).
/// Full ICU validation happens in the page when the locale is set
/// live; this rejects structurally impossible tags at the API edge.
pub fn validate_locale(locale: &str) -> Result<()> {
    let valid = !locale.is_empty()
        && locale.len() <= 35
        && locale
            .split('-')
            .all(|part| {
                !part.is_empty()
                    && part.len() <= 8
                    && part.chars().all(|c| c.is_ascii_alphanumeric())
            })
        && locale
            .split('-')
            .next()
            .map(|lang| {
                (2..=3).contains(&lang.len())
                    && lang.chars().all(|c| c.is_ascii_alphabetic())
            })
            .unwrap_or(false);
    if valid {
        Ok(())
    } else {
        Err(EngineError::InvalidArgument(format!(
            "invalid locale {locale:?} (expected a BCP-47 tag like \"ar-SA\")"
        )))
    }
}

/// Validate an IANA timezone name structurally (`Asia/Riyadh`,
/// `UTC`, `America/New_York`). Existence is verified against ICU in
/// the page when set; this rejects paths/garbage at the API edge.
pub fn validate_timezone(timezone: &str) -> Result<()> {
    let valid = !timezone.is_empty()
        && timezone.len() <= 64
        && !timezone.starts_with('/')
        && !timezone.contains("..")
        && timezone.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+')
        });
    if valid {
        Ok(())
    } else {
        Err(EngineError::InvalidArgument(format!(
            "invalid timezone {timezone:?} (expected an IANA name like \
             \"Asia/Riyadh\")"
        )))
    }
}

pub const PERMISSION_NAMES: &[&str] = &[
    "geolocation",
    "notifications",
    "camera",
    "microphone",
    "midi",
    "clipboard-read",
    "clipboard-write",
    "persistent-storage",
    "push",
    "screen-wake-lock",
    "storage-access",
    "window-management",
    "local-fonts",
    "accelerometer",
    "gyroscope",
    "magnetometer",
    "ambient-light-sensor",
    "background-sync",
    "payment-handler",
];

pub fn validate_permission(name: &str, state: &str) -> Result<()> {
    if !PERMISSION_NAMES.contains(&name) {
        return Err(EngineError::InvalidArgument(format!(
            "unknown permission {name:?}; supported: {}",
            PERMISSION_NAMES.join(", ")
        )));
    }
    if !["granted", "denied", "prompt"].contains(&state) {
        return Err(EngineError::InvalidArgument(format!(
            "permission state {state:?} must be granted, denied, or prompt"
        )));
    }
    Ok(())
}

/// Preload script installed in every document (top + frames) before
/// page scripts run. The engine's native `alert`/`confirm`/`prompt`/
/// `open` are no-ops; this replaces them with queues the driver
/// drains (dialogs, window proxies, downloads) and installs the
/// session emulation surfaces (geolocation, permissions, clipboard,
/// `navigator.onLine`, Notification permission, Intl/Date default
/// locale+timezone). Dialogs do not block page JS — see the
/// crate-level limits. `behavior` is the session's W3C
/// `unhandledPromptBehavior`; `emulation` is the session snapshot.
const PRELOAD_JS: &str = r##"(function() {
  if (window.__rapidon_preloaded) return;
  window.__rapidon_preloaded = true;
  var behavior = __RAPIDON_BEHAVIOR__;
  var accept = behavior.indexOf('accept') === 0;
  var notify = behavior.indexOf('notify') !== -1;
  window.__rapidon_dialogs = window.__rapidon_dialogs || [];
  window.__rapidon_window_opens = window.__rapidon_window_opens || [];
  window.__rapidon_proxy_actions = window.__rapidon_proxy_actions || [];
  window.__rapidon_downloads = window.__rapidon_downloads || [];
  window.__rapidon_worker_queue = window.__rapidon_worker_queue || [];
  window.__rapidon_history_queue =
    window.__rapidon_history_queue || [];
  // Driver state keys are all created here, before page script
  // runs, so no later command adds an own property to the global
  // object (WPT global_object_tentative: Reflect.ownKeys(window)
  // must not grow when script commands keep element references).
  // Later code only assigns into these existing keys.
  window.__rapidon_next = window.__rapidon_next || 0;
  window.__rapidon_elements = window.__rapidon_elements || {};
  window.__rapidon_element_ids =
    window.__rapidon_element_ids || new WeakMap();
  window.__rapidon_shadows = window.__rapidon_shadows || {};
  window.__rapidon_shadow_ids =
    window.__rapidon_shadow_ids || new WeakMap();
  window.__rapidon_async = window.__rapidon_async || {};
  window.__rapidon_window_geometry =
    window.__rapidon_window_geometry || null;
  window.__rapidon_geometry_installed =
    window.__rapidon_geometry_installed || null;
  window.__rapidon_user_context =
    window.__rapidon_user_context || 'default';
  window.__rapidon_driver_promises =
    window.__rapidon_driver_promises || {};
  window.__rapidon_bidi_handles = window.__rapidon_bidi_handles || {};
  window.__rapidon_bidi_handle_ids =
    window.__rapidon_bidi_handle_ids || new WeakMap();
  window.__rapidon_handle_next = window.__rapidon_handle_next || 0;
  window.__rapidon_internal_next = window.__rapidon_internal_next || 0;
  window.__rapidon_input = window.__rapidon_input || null;
  window.__rapidon_preload_applied =
    window.__rapidon_preload_applied || {};
  window.__rapidon_ua_override = window.__rapidon_ua_override || null;
  window.__rapidon_client_hints =
    window.__rapidon_client_hints || null;
  window.__rapidon_geo_error = window.__rapidon_geo_error || null;
  window.__rapidon_suppress_activation =
    window.__rapidon_suppress_activation || false;
  window.__rapidon_pointer_focusing =
    window.__rapidon_pointer_focusing || false;
  window.__rapidon_last_queued_open =
    window.__rapidon_last_queued_open || null;
  window.__rapidonLogHook = window.__rapidonLogHook || null;
  window.__rapidonLogQueue = window.__rapidonLogQueue || [];
  window.__rapidonChannelQueue = window.__rapidonChannelQueue || [];
  window.__rapidonWebAuthn = window.__rapidonWebAuthn || null;
  window.__rapidonCdpObjects = window.__rapidonCdpObjects || {};
  window.__rapidonCdpSeq = window.__rapidonCdpSeq || 0;
  if (!('fullScreen' in window)) {
    try {
      Object.defineProperty(window, 'fullScreen', {
        configurable: true,
        get: function() {
          var g = window.__rapidon_window_geometry;
          return !!(g && g.fullscreen);
        }
      });
    } catch (e) { window.fullScreen = false; }
  }
  // Pristine intrinsics, captured before page script can replace
  // or delete them (WPT modified_builtins: a page that deletes
  // JSON.stringify or replaces Map.prototype.get must not break
  // or observe driver commands; WebKit bug 259594 documents the
  // same failure for an injected script in the main world).
  // Driver-internal phases swap the pristine values in and the
  // page's own values back out; the client's script itself runs
  // with the page's values, exactly as page script sees them.
  (function() {
    var pairs = [
      [window, 'Set'], [window, 'Map'], [window, 'Promise'],
      [window, 'setTimeout'], [window, 'clearTimeout'],
      [Set.prototype, 'add'], [Set.prototype, 'has'],
      [Set.prototype, 'forEach'], [Set.prototype, 'delete'],
      [Map.prototype, 'get'], [Map.prototype, 'set'],
      [Map.prototype, 'has'], [Map.prototype, 'delete'],
      [Map.prototype, 'forEach'],
      [WeakMap.prototype, 'get'], [WeakMap.prototype, 'set'],
      [WeakMap.prototype, 'has'], [WeakMap.prototype, 'delete'],
      [Promise, 'race'], [Promise, 'resolve'], [Promise, 'reject'],
      [Promise, 'all'], [Promise.prototype, 'then'],
      [Promise.prototype, 'catch'], [Promise.prototype, 'finally'],
      [Reflect, 'apply'], [Reflect, 'construct'],
      [Object, 'keys'], [Object, 'defineProperty'],
      [Object, 'defineProperties'], [Object, 'setPrototypeOf'],
      [Object, 'fromEntries'], [Object, 'getOwnPropertyDescriptor'],
      [Object, 'getOwnPropertyDescriptors'],
      [Object, 'getPrototypeOf'], [Object, 'create'],
      [JSON, 'parse'], [JSON, 'stringify'],
      [Array, 'isArray'], [Array, 'from'],
      [Array.prototype, 'map'], [Array.prototype, 'forEach'],
      [Array.prototype, 'push'], [Array.prototype, 'slice'],
      [Array.prototype, 'indexOf'], [Array.prototype, 'filter'],
      [Array.prototype, 'join'],
      [String.prototype, 'split'], [String.prototype, 'startsWith'],
      [String.prototype, 'replace'], [String.prototype, 'trim'],
      [String.prototype, 'toLowerCase'],
      [String.prototype, 'indexOf'],
      [Function.prototype, 'call'], [Function.prototype, 'apply'],
      [Function.prototype, 'bind'],
      [Array.prototype, Symbol.iterator],
      [Map.prototype, Symbol.iterator],
      [Set.prototype, Symbol.iterator],
      [String.prototype, Symbol.iterator],
      // A page-added toJSON is not a pristine intrinsic; the
      // pristine value is undefined, so swapping in neutralizes
      // it for driver serialization and swapping out restores
      // the page's own.
      [Array.prototype, 'toJSON'], [Object.prototype, 'toJSON']
    ];
    try {
      if (window.Node && Node.prototype)
        pairs.push([Node.prototype, 'getRootNode']);
    } catch (e) {}
    var pristine = [];
    for (var i = 0; i < pairs.length; i++)
      pristine.push(pairs[i][0][pairs[i][1]]);
    var saved = null;
    var pristineCall = Function.prototype.call;
    var pristineHasOwn = Object.prototype.hasOwnProperty;
    window.__rapidon_swap_intrinsics = function(toPristine) {
      if (toPristine) {
        if (saved) return;
        saved = [];
        for (var i = 0; i < pairs.length; i++) {
          var obj = pairs[i][0], name = pairs[i][1];
          saved.push(
            pristineCall.call(pristineHasOwn, obj, name)
              ? obj[name] : undefined);
          try {
            // A pristine value of undefined means the property
            // does not exist natively (page-added toJSON):
            // delete it rather than assigning undefined, which
            // would create an enumerable own property that
            // leaks into serialized objects.
            if (pristine[i] === undefined) delete obj[name];
            else obj[name] = pristine[i];
          } catch (e) {}
        }
      } else {
        if (!saved) return;
        var restore = saved;
        saved = null;
        for (var i = 0; i < pairs.length; i++) {
          var obj = pairs[i][0], name = pairs[i][1];
          try {
            if (restore[i] === undefined) delete obj[name];
            else obj[name] = restore[i];
          } catch (e) {}
        }
      }
    };
    // The pristine JSON.stringify, for result encoding that must
    // not consult the page's (possibly deleted/forged) one.
    window.__rapidon_pristine_json_stringify = JSON.stringify;
  })();
  // The engine leaves isContentEditable and document.all
  // undefined; both are real platform surfaces pages and the
  // driver rely on.
  (function() {
    try {
      var proto = window.HTMLElement && window.HTMLElement.prototype;
      if (proto && !('isContentEditable' in proto)) {
        Object.defineProperty(proto, 'isContentEditable', {
          configurable: true,
          get: function() {
            var node = this;
            while (node && node.getAttribute) {
              var value = node.getAttribute('contenteditable');
              if (value !== null) {
                return value.toLowerCase() !== 'false';
              }
              node = node.parentElement;
            }
            return false;
          }
        });
      }
    } catch (e) {}
    try {
      if (document.all === undefined) {
        Object.defineProperty(document, 'all', {
          configurable: true,
          get: function() {
            return document.querySelectorAll('*');
          }
        });
      }
    } catch (e) {}
  })();
  // Focusing a contenteditable places the initial selection
  // at its start and fires selectionchange (the engine's
  // focus() sets activeElement only). Pointer-driven focus
  // is exempt: a click places the caret itself.
  (function() {
    try {
      var proto = window.HTMLElement && window.HTMLElement.prototype;
      if (!proto || typeof proto.focus !== 'function') return;
      var originalFocus = proto.focus;
      proto.focus = function() {
        var result = originalFocus.apply(this, arguments);
        try {
          if (this.isContentEditable &&
              !window.__rapidon_pointer_focusing) {
            var sel = document.getSelection &&
              document.getSelection();
            var anchor = sel && sel.anchorNode;
            var inside = anchor &&
              (anchor === this ||
               (this.contains && this.contains(anchor)));
            if (sel && !inside) {
              var range = document.createRange();
              if (this.firstChild &&
                  this.firstChild.nodeType === 3) {
                range.setStart(this.firstChild, 0);
              } else {
                range.setStart(this, 0);
              }
              range.collapse(true);
              sel.removeAllRanges();
              sel.addRange(range);
              document.dispatchEvent(new Event('selectionchange'));
            }
          }
        } catch (e) {}
        return result;
      };
    } catch (e) {}
  })();
  // ---- history + document reopen (BiDi events) ----
  // pushState/replaceState are historyUpdated (never
  // fragmentNavigated, even for fragment-only or same-URL
  // updates); document.close() after open/write re-fires
  // domContentLoaded+load for the reopened document.
  (function() {
    ['pushState', 'replaceState'].forEach(function(method) {
      try {
        var original = history[method].bind(history);
        history[method] = function(state, title, url) {
          var result = original(state, title, url);
          window.__rapidon_history_queue.push(
            {kind: 'history', url: location.href});
          return result;
        };
      } catch (e) {}
    });
    try {
      var close = document.close.bind(document);
      document.close = function() {
        var result = close();
        window.__rapidon_history_queue.push(
          {kind: 'document-close', url: location.href});
        return result;
      };
    } catch (e) {}
  })();
  // ---- worker realms (BiDi script.getRealms/realmCreated) ----
  // The engine has no worker-realm surface, so construction is
  // tracked here and drained by the driver into realm records.
  // Only successful constructions are queued; terminate() queues
  // the matching destruction.
  (function() {
    var counter = 0;
    function track(ctor, type) {
      if (typeof ctor !== 'function' || ctor.__rapidon_tracked) return ctor;
      function Wrapped(url, options) {
        var instance = new ctor(url, options);
        var localId = ++counter;
        var resolved = String(url);
        try { resolved = new URL(String(url), location.href).href; }
        catch (e) {}
        window.__rapidon_worker_queue.push(
          {kind: 'created', type: type, url: resolved,
           localId: localId});
        if (instance && typeof instance.terminate === 'function') {
          var terminate = instance.terminate.bind(instance);
          instance.terminate = function() {
            window.__rapidon_worker_queue.push(
              {kind: 'destroyed', type: type, url: resolved,
               localId: localId});
            return terminate();
          };
        }
        return instance;
      }
      Wrapped.prototype = ctor.prototype;
      Wrapped.__rapidon_tracked = true;
      return Wrapped;
    }
    try { window.Worker = track(window.Worker, 'dedicated-worker'); }
    catch (e) {}
    try {
      window.SharedWorker =
        track(window.SharedWorker, 'shared-worker');
    } catch (e) {}
    try {
      if (navigator.serviceWorker &&
          typeof navigator.serviceWorker.register === 'function' &&
          !navigator.serviceWorker.register.__rapidon_tracked) {
        var register =
          navigator.serviceWorker.register.bind(navigator.serviceWorker);
        var wrappedRegister = function(url, options) {
          var result = register(url, options);
          var resolved = String(url);
          try { resolved = new URL(String(url), location.href).href; }
          catch (e) {}
          window.__rapidon_worker_queue.push(
            {kind: 'created', type: 'service-worker', url: resolved,
             localId: ++counter});
          return result;
        };
        wrappedRegister.__rapidon_tracked = true;
        navigator.serviceWorker.register = wrappedRegister;
      }
    } catch (e) {}
  })();
  window.__rapidon_proxies = window.__rapidon_proxies || {};
  window.__rapidon_emulation = __RAPIDON_EMULATION__;
  window.__rapidon_clipboard_text = window.__rapidon_emulation.clipboardText || '';
  window.__rapidon_clipboard_out = null;
  var proxyCounter = 0;

  function emu() { return window.__rapidon_emulation || {}; }
  function permState(name) {
    var byOrigin = emu().permissionsByOrigin || {};
    var originKey = '';
    try { originKey = location.origin + '\n' + name; } catch (e) {}
    var ucKey = originKey + '\n' +
      (window.__rapidon_user_context || 'default');
    if (originKey &&
        Object.prototype.hasOwnProperty.call(byOrigin, ucKey)) {
      return byOrigin[ucKey];
    }
    if (originKey &&
        Object.prototype.hasOwnProperty.call(byOrigin, originKey)) {
      return byOrigin[originKey];
    }
    var perms = emu().permissions || {};
    if (Object.prototype.hasOwnProperty.call(perms, name)) return perms[name];
    if (name === 'notifications') {
      return (window.Notification && Notification.permission === 'granted')
        ? 'granted' : 'prompt';
    }
    if (name === 'geolocation' || name === 'camera' || name === 'microphone' ||
        name === 'midi' || name === 'clipboard-read' || name === 'clipboard-write') {
      return name.indexOf('clipboard') === 0 ? 'granted' : 'prompt';
    }
    return 'granted';
  }
  function secureContext() {
    try {
      var u = new URL(location.href);
      return u.protocol === 'https:' || u.protocol === 'about:' ||
        u.hostname === 'localhost' || u.hostname === '127.0.0.1' ||
        u.hostname === '[::1]' || u.hostname === '::1';
    } catch (e) { return true; }
  }

  // ---- dialogs: native modal dialogs (round 5) ----
  // alert/confirm/prompt are the engine's own functions, backed by
  // a synchronous host op that freezes page JS until the driver
  // resolves the dialog through the shared DialogHandle (or the
  // unhandledPromptBehavior auto-handles it). The preload must not
  // override them. __rapidon_dialogs stays defined for compat.

  // ---- window proxies ----
  function queueAction(action) { window.__rapidon_proxy_actions.push(action); }
  function makeProxy(id, url, name) {
    if (window.__rapidon_proxies[id]) {
      var existing = window.__rapidon_proxies[id];
      if (url) existing._url = url;
      return existing;
    }
    var stub = {
      _id: id, _closed: false, _url: url || 'about:blank',
      _name: name || '', _writes: [], _listeners: {}
    };
    Object.defineProperty(stub, 'closed', {
      enumerable: true, get: function() { return stub._closed; }
    });
    Object.defineProperty(stub, 'name', {
      enumerable: true,
      get: function() { return stub._name; },
      set: function(v) {
        stub._name = String(v);
        queueAction({id: id, action: 'rename', name: stub._name});
      }
    });
    var loc = {};
    function locPart(part) {
      try { return new URL(stub._url)[part] || ''; } catch (e) { return ''; }
    }
    Object.defineProperty(loc, 'href', {
      enumerable: true,
      get: function() { return stub._url; },
      set: function(v) {
        var href;
        try { href = new URL(String(v), stub._url).href; }
        catch (e) { href = String(v); }
        stub._url = href;
        queueAction({id: id, action: 'navigate', url: href});
      }
    });
    ['origin', 'protocol', 'host', 'hostname', 'port', 'pathname',
     'search', 'hash'].forEach(function(part) {
      Object.defineProperty(loc, part, {
        enumerable: true, get: function() { return locPart(part); }
      });
    });
    loc.assign = function(v) { loc.href = v; };
    loc.replace = function(v) { loc.href = v; };
    loc.reload = function() { queueAction({id: id, action: 'reload'}); };
    loc.toString = function() { return stub._url; };
    stub.location = loc;
    stub.document = {
      write: function() {
        for (var i = 0; i < arguments.length; i++) {
          stub._writes.push(String(arguments[i]));
        }
      },
      writeln: function() {
        for (var i = 0; i < arguments.length; i++) {
          stub._writes.push(String(arguments[i]) + '\n');
        }
      },
      open: function() { stub._writes = []; return stub.document; },
      close: function() {
        var html = stub._writes.join('');
        stub._writes = [];
        queueAction({id: id, action: 'write', html: html});
      },
      get title() { return ''; },
      get URL() { return stub._url; },
      get readyState() { return 'complete'; }
    };
    stub.focus = function() { queueAction({id: id, action: 'focus'}); };
    stub.blur = function() {};
    stub.close = function() {
      if (!stub._closed) {
        stub._closed = true;
        queueAction({id: id, action: 'close'});
      }
    };
    stub.postMessage = function(data, targetOrigin) {
      var cloned;
      try { cloned = data === undefined ? null : JSON.parse(JSON.stringify(data)); }
      catch (e) {
        var err = new Error('postMessage data is not structured-cloneable ' +
          'by RAPIDON (JSON-serializable data only)');
        err.name = 'DataCloneError';
        throw err;
      }
      queueAction({id: id, action: 'postMessage', data: cloned,
                   targetOrigin: targetOrigin === undefined ? '*' : String(targetOrigin)});
    };
    stub.addEventListener = function(type, fn) {
      (stub._listeners[type] = stub._listeners[type] || []).push(fn);
    };
    stub.removeEventListener = function(type, fn) {
      var list = stub._listeners[type] || [];
      var i = list.indexOf(fn);
      if (i !== -1) list.splice(i, 1);
    };
    stub.dispatchEvent = function(event) {
      var list = (stub._listeners[event.type] || []).slice();
      list.forEach(function(fn) { try { fn.call(stub, event); } catch (e) {} });
      return true;
    };
    stub.opener = null;
    Object.defineProperty(stub, 'parent', {get: function() { return stub; }});
    Object.defineProperty(stub, 'top', {get: function() { return stub; }});
    Object.defineProperty(stub, 'self', {get: function() { return stub; }});
    Object.defineProperty(stub, 'window', {get: function() { return stub; }});
    window.__rapidon_proxies[id] = stub;
    return stub;
  }
  window.__rapidon_make_proxy = makeProxy;
  window.__rapidon_queue_open = function(url, target) {
    var name = target === undefined || target === null ? '_blank' : String(target);
    if (name !== '_blank') {
      var ids = Object.keys(window.__rapidon_proxies);
      for (var i = 0; i < ids.length; i++) {
        var p = window.__rapidon_proxies[ids[i]];
        if (p._name === name && !p._closed) {
          p._url = url;
          queueAction({id: p._id, action: 'navigate', url: url});
          return p;
        }
      }
    }
    proxyCounter += 1;
    var id = 'wp-' + proxyCounter + '-' +
      Math.floor(Math.random() * 1000000000).toString(36) + '-' +
      Date.now().toString(36);
    var stub = makeProxy(id, url, name === '_blank' ? '' : name);
    window.__rapidon_window_opens.push({id: id, url: url, target: name});
    return stub;
  };
  window.open = function(url, target, features) {
    var href = '';
    try { href = url ? new URL(String(url), location.href).href : 'about:blank'; }
    catch (e) { href = String(url || 'about:blank'); }
    var name = target === undefined || target === null ? '_blank' : String(target);
    if (name === '_self') { location.href = href; return window; }
    if (name === '_top' || name === '_parent') {
      try { window.top.location.href = href; return window.top; }
      catch (e) { location.href = href; return window; }
    }
    return window.__rapidon_queue_open(href, name);
  };
  var nativeClose = window.close;
  window.close = function() {
    queueAction({id: '__self__', action: 'close'});
  };
  window.__rapidon_set_opener = function(handle, url, name) {
    var stub = makeProxy('handle:' + handle, url || 'about:blank', name || '');
    try {
      Object.defineProperty(window, 'opener', {
        configurable: true, enumerable: true, get: function() { return stub; }
      });
    } catch (e) { window.opener = stub; }
    return stub;
  };
  window.__rapidon_sync_proxies = function(list) {
    (list || []).forEach(function(item) {
      var stub = window.__rapidon_proxies[item.id];
      if (!stub) return;
      stub._closed = !!item.closed;
      if (item.url) stub._url = item.url;
      if (item.name !== undefined && item.name !== null) stub._name = item.name;
    });
  };
  window.__rapidon_deliver_message = function(data, origin, sourceHandle) {
    var source = sourceHandle
      ? makeProxy('handle:' + sourceHandle, origin || 'about:blank', '')
      : null;
    var event;
    try {
      event = new MessageEvent('message', {data: data, origin: origin || '',
                                           source: source});
    } catch (e) {
      event = new Event('message');
      try {
        Object.defineProperty(event, 'data', {value: data});
        Object.defineProperty(event, 'origin', {value: origin || ''});
        Object.defineProperty(event, 'source', {value: source});
      } catch (e2) {}
    }
    if (typeof window.__obscura_markTrusted === 'function' &&
        typeof window.__obscura_dispatchDomEvent === 'function') {
      try {
        return window.__obscura_dispatchDomEvent(
          window, window.__obscura_markTrusted(event));
      } catch (e) {}
    }
    return window.dispatchEvent(event);
  };
  // Native-activation suppression: __rapidon_activate sets this flag
  // while calling el.click() so the engine's activation behaviour
  // (toggle/navigation/submit/label forwarding) runs without page
  // handlers seeing a second, duplicate click — the trusted click
  // was already dispatched. Registered in the preload, before any
  // page script, so capture listeners added by the page cannot
  // observe the suppressed click either.
  document.addEventListener('click', function(event) {
    if (window.__rapidon_suppress_activation) {
      // No preventDefault: that would cancel the native activation
      // behaviour (checkbox toggle) this click exists to trigger.
      event.stopImmediatePropagation();
      event.stopPropagation();
    }
  }, true);
  document.addEventListener('click', function(event) {
    if (event.defaultPrevented) return;
    var node = event.target;
    var anchor = node && node.closest ? node.closest('a') : null;
    if (!anchor || !anchor.href) return;
    if (anchor.hasAttribute && anchor.hasAttribute('download')) {
      event.preventDefault();
      window.__rapidon_downloads.push({
        url: anchor.href,
        filename: anchor.getAttribute('download') || ''
      });
      return;
    }
    var target = anchor.getAttribute ? anchor.getAttribute('target') : null;
    if (!target) return;
    var name = String(target);
    var lower = name.toLowerCase();
    if (lower === '_self' || lower === '_top' || lower === '_parent') return;
    event.preventDefault();
    var queuedTarget = lower === '_blank' ? '_blank' : name;
    window.__rapidon_last_queued_open = {
      url: anchor.href, target: queuedTarget, time: Date.now()
    };
    window.__rapidon_queue_open(anchor.href, queuedTarget);
  }, false);

  // Inline element wrapping block-level content (e.g.
  // <a><div></div></a>): the engine layout gives the inline
  // element no box, so getClientRects() is empty and
  // getBoundingClientRect() is 0x0 even though it renders at
  // the block child's geometry. Chrome's block-in-inline
  // split produces anonymous boxes whose union is the inline
  // element's rect. Report that union when the native rect
  // is empty/zero and a descendant has real geometry.
  try {
    var nativeClientRects = Element.prototype.getClientRects;
    var nativeBoundingRect = Element.prototype.getBoundingClientRect;
    var unionRect = function(el) {
      var left = Infinity, top = Infinity;
      var right = -Infinity, bottom = -Infinity;
      var walk = function(node) {
        var kids = node.children || [];
        for (var i = 0; i < kids.length; i++) {
          var r = nativeBoundingRect.call(kids[i]);
          if (r.width > 0 || r.height > 0) {
            left = Math.min(left, r.left);
            top = Math.min(top, r.top);
            right = Math.max(right, r.right);
            bottom = Math.max(bottom, r.bottom);
          } else {
            walk(kids[i]);
          }
        }
      };
      walk(el);
      if (left === Infinity) return null;
      return {x: left, y: top, left: left, top: top,
              right: right, bottom: bottom,
              width: right - left, height: bottom - top};
    };
    var asDOMRect = function(r) {
      try {
        return new DOMRect(r.x, r.y, r.width, r.height);
      } catch (e) {
        r.toJSON = function() {
          return {x: r.x, y: r.y, width: r.width,
                  height: r.height, top: r.top, right: r.right,
                  bottom: r.bottom, left: r.left};
        };
        return r;
      }
    };
    Element.prototype.getClientRects = function() {
      var rects = nativeClientRects.call(this);
      var empty = !rects || rects.length === 0;
      if (!empty) {
        var allZero = true;
        for (var i = 0; i < rects.length; i++) {
          if (rects[i].width > 0 || rects[i].height > 0) {
            allZero = false; break;
          }
        }
        empty = allZero;
      }
      if (empty && this.children && this.children.length) {
        var union = unionRect(this);
        if (union) {
          var list = [asDOMRect(union)];
          list.item = function(index) {
            return list[index] || null;
          };
          return list;
        }
      }
      return rects;
    };
    Element.prototype.getBoundingClientRect = function() {
      var rect = nativeBoundingRect.call(this);
      if ((!rect || (rect.width === 0 && rect.height === 0)) &&
          this.children && this.children.length) {
        var union = unionRect(this);
        if (union) return asDOMRect(union);
      }
      return rect;
    };
  } catch (e) {}

  // Form-control state across history traversal: a browser
  // restores input values/checkedness when navigating back
  // to a document, including mutations made by the page's
  // own pagehide handler. Capture after pagehide handlers
  // have run (microtask checkpoint), keyed by URL in
  // sessionStorage; the driver sets the restore flag before
  // a back/forward/refresh traversal, and the new document
  // applies the saved state on DOMContentLoaded.
  try {
    var formKey = function() {
      return '__rapidon_form_state:' + location.href;
    };
    var captureFormState = function() {
      try {
        var controls = document.querySelectorAll(
          'input, textarea, select');
        if (!controls.length) return;
        var state = [];
        for (var i = 0; i < controls.length; i++) {
          var c = controls[i];
          state.push({tag: c.tagName,
                      type: c.type || '',
                      value: c.value,
                      checked: !!c.checked,
                      selectedIndex: c.selectedIndex});
        }
        sessionStorage.setItem(formKey(), JSON.stringify(state));
      } catch (e) {}
    };
    window.addEventListener('pagehide', captureFormState);
    // The engine calls this after every pagehide handler
    // (including <body onpagehide>) has run: a browser saves
    // form state after unload handlers, so a pagehide
    // mutation (checked=true) is what gets restored. A
    // queued microtask is dropped when the document is
    // replaced, so the final capture is synchronous.
    window.__rapidon_capture_form_state = captureFormState;
    var restoreFormState = function() {
      try {
        if (!sessionStorage.getItem('__rapidon_restore_form')) {
          return;
        }
        sessionStorage.removeItem('__rapidon_restore_form');
        var raw = sessionStorage.getItem(formKey());
        if (!raw) return;
        var state = JSON.parse(raw);
        var controls = document.querySelectorAll(
          'input, textarea, select');
        for (var i = 0; i < controls.length && i < state.length;
             i++) {
          var c = controls[i], saved = state[i];
          if (c.tagName !== saved.tag) continue;
          if (saved.tag === 'SELECT') {
            if (typeof saved.selectedIndex === 'number' &&
                saved.selectedIndex >= 0) {
              c.selectedIndex = saved.selectedIndex;
            }
          } else if (c.type === 'checkbox' ||
                     c.type === 'radio') {
            c.checked = !!saved.checked;
          } else if (c.type !== 'file' &&
                     typeof saved.value === 'string') {
            c.value = saved.value;
          }
        }
      } catch (e) {}
    };
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded',
                                restoreFormState);
    } else {
      restoreFormState();
    }
  } catch (e) {}

  // FedCM (round 100%, D1): no IdentityCredential surface in
  // the engine; an identity request must reject explicitly
  // instead of silently resolving null. The WebAuthn polyfill
  // (driver-injected) replaces credentials.get wholesale when
  // an authenticator is registered and is unaffected.
  try {
    if (navigator.credentials && navigator.credentials.get) {
      var nativeCredGet = navigator.credentials.get.bind(
        navigator.credentials);
      navigator.credentials.get = function(options) {
        if (options && options.identity) {
          return Promise.reject(new DOMException(
            'FedCM is not supported: the engine has no ' +
            'IdentityCredential implementation',
            'NotSupportedError'));
        }
        return nativeCredGet(options);
      };
    }
  } catch (e) {}

  // ---- geolocation / permissions / clipboard / onLine ----
  function applyEmulation(state) {
    var previousOffline = !!emu().offline;
    window.__rapidon_emulation = state || {};
    if (state && state.clipboardText !== undefined &&
        state.clipboardText !== null) {
      window.__rapidon_clipboard_text = String(state.clipboardText);
    }
    if (!!emu().offline !== previousOffline) {
      try {
        window.dispatchEvent(new Event(emu().offline ? 'offline' : 'online'));
      } catch (e) {}
    }
    if (state && state.touchPoints !== undefined &&
        state.touchPoints !== null) {
      try {
        Object.defineProperty(navigator, 'maxTouchPoints', {
          configurable: true, enumerable: true,
          get: function() { return emu().touchPoints || 0; }
        });
      } catch (e) {}
    }
  }
  window.__rapidon_apply_emulation = applyEmulation;
  try {
    Object.defineProperty(navigator, 'onLine', {
      configurable: true, enumerable: true,
      get: function() { return !emu().offline; }
    });
  } catch (e) {}
  // Round 100% (C1): per-context user-agent / client-hints
  // overrides. The driver sets window.__rapidon_ua_override /
  // __rapidon_client_hints (layered global < userContext <
  // context, re-applied after navigations); null/absent falls
  // back to the engine's native identity captured here.
  try {
    var nativeUA = navigator.userAgent;
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true, enumerable: true,
      get: function() {
        return window.__rapidon_ua_override || nativeUA;
      }
    });
    var nativeUAD = navigator.userAgentData || null;
    Object.defineProperty(navigator, 'userAgentData', {
      configurable: true, enumerable: true,
      get: function() {
        var hints = window.__rapidon_client_hints;
        if (!hints) return nativeUAD;
        return {
          brands: hints.brands || [],
          mobile: !!hints.mobile,
          platform: hints.platform || '',
          getHighEntropyValues: function(keys) {
            var out = {
              brands: hints.brands || [],
              mobile: !!hints.mobile,
              platform: hints.platform || ''
            };
            (keys || []).forEach(function(k) {
              if (hints[k] !== undefined) out[k] = hints[k];
            });
            return Promise.resolve(out);
          },
          toJSON: function() {
            return {
              brands: hints.brands || [],
              mobile: !!hints.mobile,
              platform: hints.platform || ''
            };
          }
        };
      }
    });
  } catch (e) {}
  try {
    navigator.geolocation = {
      getCurrentPosition: function(success, error, options) {
        var state = permState('geolocation');
        var geo = emu().geolocation;
        var geoError = window.__rapidon_geo_error || null;
        setTimeout(function() {
          if (geoError) {
            // BiDi emulation.setGeolocationOverride error
            // (round 100%, C1): positionUnavailable -> code 2.
            if (typeof error === 'function') {
              error({code: geoError.code || 2,
                message: geoError.message || 'Position unavailable',
                PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2,
                TIMEOUT: 3});
            }
            return;
          }
          if (state === 'denied' || !geo) {
            if (typeof error === 'function') {
              error({code: 1, message: state === 'denied'
                ? 'User denied Geolocation'
                : 'Geolocation is not set for this RAPIDON session; ' +
                  'set it via POST /session/{id}/rapidon/geolocation',
                PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3});
            }
            return;
          }
          if (typeof success === 'function') {
            success({
              coords: {
                latitude: geo.latitude, longitude: geo.longitude,
                accuracy: geo.accuracy === undefined ? 10 : geo.accuracy,
                altitude: geo.altitude === undefined ? null : geo.altitude,
                altitudeAccuracy: null, heading: null, speed: null
              },
              timestamp: Date.now()
            });
          }
        }, 0);
      },
      watchPosition: function(success, error, options) {
        this.getCurrentPosition(success, error, options);
        return 1;
      },
      clearWatch: function() {}
    };
  } catch (e) {}
  try {
    navigator.permissions = {
      query: function(params) {
        var name = params && params.name;
        var known = ['geolocation', 'notifications', 'camera', 'microphone',
          'midi', 'clipboard-read', 'clipboard-write', 'persistent-storage',
          'push', 'screen-wake-lock', 'storage-access', 'window-management',
          'local-fonts', 'accelerometer', 'gyroscope', 'magnetometer',
          'ambient-light-sensor', 'background-sync', 'payment-handler'];
        if (known.indexOf(name) === -1) {
          return Promise.reject(new TypeError(
            "Failed to execute 'query' on 'Permissions': " +
            "The provided value '" + name + "' is not a valid enum value"));
        }
        var status = {state: permState(name), name: name, onchange: null,
                      addEventListener: function() {},
                      removeEventListener: function() {},
                      dispatchEvent: function() { return true; }};
        return Promise.resolve(status);
      }
    };
  } catch (e) {}
  if (typeof window.ClipboardItem === 'undefined') {
    window.ClipboardItem = function(items) {
      this._items = items || {};
      this.types = Object.keys(this._items);
    };
    window.ClipboardItem.prototype.getType = function(type) {
      var value = this._items[type];
      if (value === undefined) {
        return Promise.reject(new DOMException(
          'The type ' + type + ' was not found', 'NotFoundError'));
      }
      if (value instanceof Blob) return Promise.resolve(value);
      return Promise.resolve(new Blob([String(value)], {type: type}));
    };
  }
  function clipboardGuard(write) {
    if (!secureContext()) {
      return new DOMException(
        'Clipboard API requires a secure context', 'NotAllowedError');
    }
    var state = permState(write ? 'clipboard-write' : 'clipboard-read');
    if (state === 'denied') {
      return new DOMException(
        'Clipboard permission denied for this RAPIDON session',
        'NotAllowedError');
    }
    return null;
  }
  try {
    navigator.clipboard = {
      writeText: function(text) {
        var err = clipboardGuard(true);
        if (err) return Promise.reject(err);
        window.__rapidon_clipboard_text = String(text);
        window.__rapidon_clipboard_out = window.__rapidon_clipboard_text;
        return Promise.resolve();
      },
      readText: function() {
        var err = clipboardGuard(false);
        if (err) return Promise.reject(err);
        return Promise.resolve(window.__rapidon_clipboard_text || '');
      },
      write: function(items) {
        var err = clipboardGuard(true);
        if (err) return Promise.reject(err);
        var self = this;
        var chain = Promise.resolve();
        (items || []).forEach(function(item) {
          chain = chain.then(function() {
            if (item && typeof item.getType === 'function') {
              return item.getType('text/plain').then(function(blob) {
                return blob.text();
              }).then(function(text) {
                window.__rapidon_clipboard_text = String(text);
                window.__rapidon_clipboard_out =
                  window.__rapidon_clipboard_text;
              }).catch(function() {});
            }
          });
        });
        return chain;
      },
      read: function() {
        var err = clipboardGuard(false);
        if (err) return Promise.reject(err);
        var text = window.__rapidon_clipboard_text || '';
        return Promise.resolve([new ClipboardItem({
          'text/plain': new Blob([text], {type: 'text/plain'})
        })]);
      }
    };
  } catch (e) {}
  if (typeof window.Notification !== 'undefined') {
    try {
      Object.defineProperty(window.Notification, 'permission', {
        configurable: true, enumerable: true,
        get: function() {
          var state = permState('notifications');
          return state === 'granted' ? 'granted'
            : state === 'denied' ? 'denied' : 'default';
        }
      });
      window.Notification.requestPermission = function(callback) {
        var result = window.Notification.permission;
        if (typeof callback === 'function') callback(result);
        return Promise.resolve(result);
      };
    } catch (e) {}
  }

  // ---- locale / timezone: default-locale injection into real ICU ----
  // The engine pins ICU's process-global default locale to en-US and
  // the process timezone is shared by every session, so a per-session
  // locale/timezone cannot come from ICU defaults. Instead the
  // session locale/timezone become the *default* arguments of the
  // Intl constructors (exactly what a browser does with the user's
  // language/zone): all formatting is still done by V8/ICU with
  // those values, and an explicit locale/timeZone argument from the
  // page always wins.
  var NativeIntl = window.Intl;
  function wrapIntlCtor(name, injectTimezone) {
    var Original = NativeIntl && NativeIntl[name];
    if (typeof Original !== 'function') return;
    function Wrapped(locales, options) {
      var locale = locales;
      if (locale === undefined && emu().locale) locale = emu().locale;
      var opts = options;
      if (injectTimezone && emu().timezone) {
        opts = {};
        if (options) {
          Object.keys(options).forEach(function(k) { opts[k] = options[k]; });
        }
        if (opts.timeZone === undefined) opts.timeZone = emu().timezone;
      }
      return new Original(locale, opts);
    }
    Wrapped.prototype = Original.prototype;
    Object.keys(Original).forEach(function(k) {
      try { Wrapped[k] = Original[k]; } catch (e) {}
    });
    if (typeof Original.supportedLocalesOf === 'function') {
      Wrapped.supportedLocalesOf = function(locales, options) {
        return Original.supportedLocalesOf(locales, options);
      };
    }
    try { NativeIntl[name] = Wrapped; } catch (e) {}
  }
  if (NativeIntl) {
    wrapIntlCtor('DateTimeFormat', true);
    wrapIntlCtor('NumberFormat', false);
    wrapIntlCtor('Collator', false);
    wrapIntlCtor('PluralRules', false);
    wrapIntlCtor('RelativeTimeFormat', false);
    wrapIntlCtor('ListFormat', false);
    wrapIntlCtor('DisplayNames', false);
    wrapIntlCtor('Segmenter', false);
  }
  function tzParts(date, timeZone) {
    var fmt = new NativeIntl.DateTimeFormat('en-US', {
      timeZone: timeZone, hourCycle: 'h23', weekday: 'short',
      year: 'numeric', month: 'short', day: '2-digit',
      hour: '2-digit', minute: '2-digit', second: '2-digit',
      timeZoneName: 'longOffset'
    });
    var parts = {};
    fmt.formatToParts(date).forEach(function(p) { parts[p.type] = p.value; });
    return parts;
  }
  function tzOffsetMinutes(date, timeZone) {
    var fmt = new NativeIntl.DateTimeFormat('en-US', {
      timeZone: timeZone, hourCycle: 'h23',
      year: 'numeric', month: '2-digit', day: '2-digit',
      hour: '2-digit', minute: '2-digit', second: '2-digit'
    });
    var parts = {};
    fmt.formatToParts(date).forEach(function(p) { parts[p.type] = p.value; });
    var asUTC = Date.UTC(+parts.year, +parts.month - 1, +parts.day,
                         +parts.hour % 24, +parts.minute, +parts.second);
    return Math.round((date.getTime() - asUTC) / 60000);
  }
  var nativeGetTimezoneOffset = Date.prototype.getTimezoneOffset;
  var nativeToString = Date.prototype.toString;
  var nativeToDateString = Date.prototype.toDateString;
  var nativeToTimeString = Date.prototype.toTimeString;
  Date.prototype.getTimezoneOffset = function() {
    if (!emu().timezone || isNaN(this.getTime())) {
      return nativeGetTimezoneOffset.call(this);
    }
    return tzOffsetMinutes(this, emu().timezone);
  };
  Date.prototype.toString = function() {
    if (!emu().timezone || isNaN(this.getTime())) {
      return nativeToString.call(this);
    }
    var p = tzParts(this, emu().timezone);
    var offset = -tzOffsetMinutes(this, emu().timezone);
    var sign = offset < 0 ? '-' : '+';
    var abs = Math.abs(offset);
    var hh = String(Math.floor(abs / 60)).padStart(2, '0');
    var mm = String(abs % 60).padStart(2, '0');
    var zoneName = (p.timeZoneName || '').replace('GMT', '').trim();
    return p.weekday + ' ' + p.month + ' ' + p.day + ' ' + p.year + ' ' +
      p.hour + ':' + p.minute + ':' + p.second + ' GMT' + sign + hh + mm +
      (zoneName ? ' (' + zoneName + ')' : ' (' + emu().timezone + ')');
  };
  Date.prototype.toDateString = function() {
    if (!emu().timezone || isNaN(this.getTime())) {
      return nativeToDateString.call(this);
    }
    var p = tzParts(this, emu().timezone);
    return p.weekday + ' ' + p.month + ' ' + p.day + ' ' + p.year;
  };
  Date.prototype.toTimeString = function() {
    if (!emu().timezone || isNaN(this.getTime())) {
      return nativeToTimeString.call(this);
    }
    var full = this.toString();
    return full.slice(full.indexOf(':') - 2);
  };
  ['toLocaleString', 'toLocaleDateString', 'toLocaleTimeString']
    .forEach(function(name) {
      var native = Date.prototype[name];
      Date.prototype[name] = function(locales, options) {
        var locale = locales === undefined && emu().locale
          ? emu().locale : locales;
        var opts = options;
        if (emu().timezone) {
          opts = {};
          if (options) {
            Object.keys(options).forEach(function(k) { opts[k] = options[k]; });
          }
          if (opts.timeZone === undefined) opts.timeZone = emu().timezone;
        }
        return native.call(this, locale, opts);
      };
    });
  ['toLocaleString'].forEach(function(name) {
    var native = Number.prototype[name];
    Number.prototype[name] = function(locales, options) {
      var locale = locales === undefined && emu().locale
        ? emu().locale : locales;
      return native.call(this, locale, options);
    };
  });
})();
"##;

/// Console/error capture hook (BiDi log.entryAdded + classic
/// get_log), installed by the preload before any page script
/// runs (round 9) so load-time console calls and uncaught
/// errors are captured, not only post-load ones. Entries
/// queue on the document; the driver drains them.
pub const LOG_HOOK_JS: &str = r#"
(function () {
  if (window.__rapidonLogHook) return;
  window.__rapidonLogHook = true;
  window.__rapidonLogQueue = window.__rapidonLogQueue || [];
  var ser = function (a, depth) {
    // Remote-value shape for log args (round 9): primitives
    // exact, containers bounded, everything else named by
    // its real type — never a fabricated value.
    if (a === undefined) return {type: "undefined"};
    if (a === null) return {type: "null"};
    var t = typeof a;
    if (t === "string" || t === "boolean") return {type: t, value: a};
    if (t === "number") {
      if (Number.isNaN(a)) return {type: "number", value: "NaN"};
      if (a === Infinity) return {type: "number", value: "Infinity"};
      if (a === -Infinity) return {type: "number", value: "-Infinity"};
      if (Object.is(a, -0)) return {type: "number", value: "-0"};
      return {type: "number", value: a};
    }
    if (t === "bigint") return {type: "bigint", value: String(a)};
    if (t === "symbol") return {type: "symbol"};
    if (t === "function") return {type: "function"};
    if (a instanceof Date) return {type: "date", value: a.toISOString()};
    if (a instanceof RegExp) {
      return {type: "regexp",
              value: {pattern: a.source, flags: a.flags}};
    }
    if (a instanceof Error) {
      return {type: "error",
              value: {name: a.name, message: a.message}};
    }
    if (a && a.nodeType) return {type: "node"};
    if (depth <= 0) {
      return Array.isArray(a) ? {type: "array"} : {type: "object"};
    }
    if (Array.isArray(a)) {
      return {type: "array",
              value: a.map(function (v) { return ser(v, depth - 1); })};
    }
    if (a instanceof Map) {
      var entries = [];
      a.forEach(function (v, k) {
        entries.push([ser(k, depth - 1), ser(v, depth - 1)]);
      });
      return {type: "map", value: entries};
    }
    if (a instanceof Set) {
      var values = [];
      a.forEach(function (v) { values.push(ser(v, depth - 1)); });
      return {type: "set", value: values};
    }
    var pairs = [];
    try {
      Object.keys(a).forEach(function (k) {
        pairs.push([k, ser(a[k], depth - 1)]);
      });
    } catch (e) {}
    return {type: "object", value: pairs};
  };
  var frames = function (stack, drop) {
    // V8 stack text -> BiDi callFrames. `drop` removes the
    // hook's own frames (push + console wrapper) so the
    // first frame is the page call site.
    var out = [];
    String(stack || "").split("\n").forEach(function (line) {
      var m = line.match(/^\s*at\s+(?:(.+?)\s+\()?(.+):(\d+):(\d+)\)?\s*$/);
      if (!m) return;
      var name = m[1] || "";
      if (name === "<anonymous>") name = "";
      out.push({functionName: name, url: m[2],
                lineNumber: parseInt(m[3], 10),
                columnNumber: parseInt(m[4], 10)});
    });
    return out.slice(drop || 0);
  };
  var push = function (level, method, args) {
    try {
      var parts = [];
      var serialized = [];
      for (var i = 0; i < args.length; i++) {
        var a = args[i];
        serialized.push(ser(a, 3));
        if (typeof a === "string") parts.push(a);
        else if (a === null || a === undefined) parts.push(String(a));
        else if (a instanceof Error) {
          parts.push(a.name + ": " + a.message);
        } else if (Array.isArray(a)) {
          parts.push("Array(" + a.length + ")");
        } else if (a instanceof Set) {
          parts.push("Set(" + a.size + ")");
        } else if (a instanceof Map) {
          parts.push("Map(" + a.size + ")");
        } else if (a && typeof a === "object" &&
                   typeof a.name === "string" &&
                   typeof a.message === "string" &&
                   a.constructor && /Error|Exception/.test(a.constructor.name)) {
          parts.push(a.name + ": " + a.message);
        } else if (typeof a === "object") {
          parts.push("Object(" + Object.keys(a).length + ")");
        } else {
          parts.push(String(a));
        }
      }
      window.__rapidonLogQueue.push({
        level: level, method: method, type: "console",
        text: parts.join(" "), timestamp: Date.now(),
        args: serialized,
        stackTrace: {callFrames: frames(new Error().stack, 2)},
        url: location.href});
      if (window.__rapidonLogQueue.length > 500) {
        window.__rapidonLogQueue.splice(0,
          window.__rapidonLogQueue.length - 500);
      }
    } catch (e) {}
  };
  var levels = {log: "info", info: "info", warn: "warn",
    error: "error", debug: "debug", trace: "debug",
    table: "info", dir: "info", count: "info",
    group: "info", groupCollapsed: "info", timeEnd: "info",
    assert: "error"};
  // Real timer/counter registries (round 9): timeLog/timeEnd
  // report measured elapsed time, duplicate/missing labels
  // and countReset of an unknown label warn, as consoles do.
  var timers = {};
  var counters = {};
  var labelOf = function (args) {
    return args.length && args[0] !== undefined
      ? String(args[0]) : "default";
  };
  ["time", "timeLog", "timeEnd", "count", "countReset"]
    .forEach(function (m) {
    var original = console[m] ? console[m].bind(console) : function () {};
    console[m] = function () {
      var label = labelOf(arguments);
      if (m === "time") {
        if (label in timers) {
          push("warn", "time",
               ["Timer '" + label + "' already exists"]);
        } else {
          timers[label] = Date.now();
        }
      } else if (m === "timeLog" || m === "timeEnd") {
        if (!(label in timers)) {
          push("warn", m, ["Timer '" + label + "' does not exist"]);
        } else {
          var elapsed = (Date.now() - timers[label]).toFixed(3);
          var rest = Array.prototype.slice.call(arguments, 1);
          push("info", m,
               [label + ": " + elapsed + " ms"].concat(rest));
          if (m === "timeEnd") delete timers[label];
        }
      } else if (m === "count") {
        counters[label] = (counters[label] || 0) + 1;
        push("info", "count", [label + ": " + counters[label]]);
      } else if (m === "countReset") {
        if (!(label in counters)) {
          push("warn", "countReset",
               ["Count for '" + label + "' does not exist"]);
        } else {
          counters[label] = 0;
        }
      }
      return original.apply(null, arguments);
    };
  });
  delete levels.count;
  delete levels.timeEnd;
  Object.keys(levels).forEach(function (m) {
    var original = console[m] ? console[m].bind(console) : function () {};
    console[m] = function () {
      // console.assert only reports when the assertion fails;
      // the message args follow the condition.
      if (m === "assert") {
        if (!arguments[0]) {
          var rest = Array.prototype.slice.call(arguments, 1);
          push("error", "assert",
               rest.length ? rest : ["Assertion failed"]);
        }
        return original.apply(null, arguments);
      }
      push(levels[m], m, arguments);
      return original.apply(null, arguments);
    };
  });
  window.addEventListener("error", function (event) {
    window.__rapidonLogQueue.push({
      level: "error", method: null, type: "javascript",
      text: String(event.message || event.error || "error"),
      timestamp: Date.now(), url: location.href,
      stackTrace: {callFrames:
        frames(event.error && event.error.stack, 0)},
      stack: event.error && event.error.stack || ""});
  });
  window.addEventListener("unhandledrejection", function (event) {
    var reason = event.reason;
    window.__rapidonLogQueue.push({
      level: "error", method: null, type: "javascript",
      text: "Unhandled rejection: " +
        (reason && reason.message || String(reason)),
      timestamp: Date.now(), url: location.href,
      stackTrace: {callFrames:
        frames(reason && reason.stack, 0)},
      stack: reason && reason.stack || ""});
  });
})();
"#;

fn preload_script(behavior: &str, emulation: &EmulationState) -> String {
    format!("{PRELOAD_JS}\n{LOG_HOOK_JS}")
        .replace(
            "__RAPIDON_BEHAVIOR__",
            &serde_json::to_string(behavior).unwrap(),
        )
        .replace(
            "__RAPIDON_EMULATION__",
            &serde_json::to_string(&emulation.snapshot_json()).unwrap(),
        )
}

// ---------------------------------------------------------------------
// Request interception (engine `enable_interception` channel)
// ---------------------------------------------------------------------

/// One interception rule. Matching is deliberately small and
/// predictable: `url_pattern` is a glob (`*` = any run of
/// characters, everything else literal) matched against the full
/// URL, or a plain substring when it contains no `*`. `method` and
/// `resource_type` are case-insensitive exact matches when present.
/// The first matching rule wins.
///
/// Honest scope, from the engine: interception sees document
/// navigations, JS `fetch()`/XHR, and script subresources. The
/// intercepted request carries method/URL/headers/resource type and
/// the exact original request body (round 5); continuing without a
/// body override preserves the original bytes in the engine.
#[derive(Debug, Clone)]
pub struct InterceptRule {
    pub id: String,
    pub url_pattern: String,
    pub method: Option<String>,
    pub resource_type: Option<String>,
    pub action: InterceptAction,
}

#[derive(Debug, Clone)]
pub enum InterceptAction {
    /// Fail the request (fetch rejects / navigation errors).
    Block { reason: String },
    /// Answer locally without contacting the server.
    Mock {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// Continue with header overrides merged over the original
    /// headers (a `null` value in the driver payload removes one).
    ModifyHeaders { headers: Vec<(String, Option<String>)> },
    /// Continue at a different URL (same scheme for navigations,
    /// per the engine). This is a rewrite: the response is the
    /// target's, with no intermediate 3xx hop.
    Redirect { url: String },
    /// Wait, then continue unchanged.
    Delay { delay_ms: u64 },
    /// Continue with a replaced request body (D14), optionally
    /// with header overrides merged the same way as ModifyHeaders.
    ModifyBody {
        body: Vec<u8>,
        headers: Vec<(String, Option<String>)>,
    },
}

impl InterceptRule {
    pub fn matches(&self, url: &str, method: &str, resource_type: &str) -> bool {
        if let Some(want) = &self.method {
            if !want.eq_ignore_ascii_case(method) {
                return false;
            }
        }
        if let Some(want) = &self.resource_type {
            if !want.eq_ignore_ascii_case(resource_type) {
                return false;
            }
        }
        glob_match(&self.url_pattern, url)
    }

    pub fn action_name(&self) -> &'static str {
        match self.action {
            InterceptAction::Block { .. } => "block",
            InterceptAction::Mock { .. } => "mock",
            InterceptAction::ModifyHeaders { .. } => "modifyHeaders",
            InterceptAction::Redirect { .. } => "redirect",
            InterceptAction::Delay { .. } => "delay",
            InterceptAction::ModifyBody { .. } => "modifyBody",
        }
    }

    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "id": self.id,
            "urlPattern": self.url_pattern,
            "method": self.method,
            "resourceType": self.resource_type,
            "action": self.action_name(),
        });
        match &self.action {
            InterceptAction::Block { reason } => value["reason"] = json!(reason),
            InterceptAction::Mock {
                status,
                headers,
                body,
            } => {
                value["status"] = json!(status);
                value["headers"] = Value::Object(
                    headers
                        .iter()
                        .map(|(k, v)| (k.clone(), json!(v)))
                        .collect(),
                );
                value["body"] = json!(String::from_utf8_lossy(body));
                value["bodySize"] = json!(body.len());
            }
            InterceptAction::ModifyHeaders { headers } => {
                value["headers"] = Value::Object(
                    headers
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                v.as_ref().map(|s| json!(s)).unwrap_or(Value::Null),
                            )
                        })
                        .collect(),
                );
            }
            InterceptAction::Redirect { url } => value["url"] = json!(url),
            InterceptAction::Delay { delay_ms } => value["delayMs"] = json!(delay_ms),
            InterceptAction::ModifyBody { body, headers } => {
                value["body"] = json!(String::from_utf8_lossy(body));
                value["bodySize"] = json!(body.len());
                value["headers"] = Value::Object(
                    headers
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                v.as_ref().map(|s| json!(s)).unwrap_or(Value::Null),
                            )
                        })
                        .collect(),
                );
            }
        }
        value
    }
}

/// Glob match: `*` matches any run (including empty), all other
/// characters are literal. A pattern without `*` is a substring
/// match, which is what most rule authors mean by a URL fragment.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if !pattern.contains('*') {
        return text.contains(pattern);
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut pos = 0usize;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            if !text[pos..].starts_with(part) {
                return false;
            }
            pos += part.len();
        } else if i == parts.len() - 1 {
            return text[pos..].ends_with(part)
                && text.len() - part.len() >= pos;
        } else {
            match text[pos..].find(part) {
                Some(found) => pos += found + part.len(),
                None => return false,
            }
        }
    }
    true
}

/// Shared interception + network-conditions state for one browser.
/// The resolver task of every page reads this on each request, so
/// rule changes apply to already-open windows immediately.
/// One WebDriver BiDi `network.addIntercept` registration
/// (round 5h; response/auth phases round 5k).
#[derive(Debug, Clone)]
pub struct BidiIntercept {
    pub id: String,
    pub phases: Vec<String>,
    pub url_patterns: Vec<BidiUrlPattern>,
    /// BiDi context scope (empty = all contexts).
    pub contexts: Vec<String>,
    /// BiDi user-context scope (empty = all).
    pub user_contexts: Vec<String>,
}

/// BiDi URLPattern: either a string pattern (substring, `*`
/// glob) or the component form.
#[derive(Debug, Clone)]
pub enum BidiUrlPattern {
    Text(String),
    Components {
        protocol: Option<String>,
        hostname: Option<String>,
        port: Option<String>,
        pathname: Option<String>,
        search: Option<String>,
    },
}

impl BidiUrlPattern {
    pub fn matches(&self, url: &str) -> bool {
        match self {
            BidiUrlPattern::Text(pattern) => {
                // A full URL is a URLPattern string: scheme
                // and host compare case-insensitively, the
                // default port and an empty path normalize,
                // userinfo and fragment are ignored. Anything
                // else keeps the driver's substring/glob
                // shorthand ("/img.png", "*://*/x*").
                if pattern.contains("://")
                    && !pattern.contains('*')
                {
                    if let (Ok(want), Ok(got)) = (
                        url::Url::parse(pattern),
                        url::Url::parse(url),
                    ) {
                        let port = |u: &url::Url| {
                            u.port().or_else(|| {
                                u.port_or_known_default()
                            })
                        };
                        return want.scheme() == got.scheme()
                            && want.host_str().map(|h| {
                                h.to_ascii_lowercase()
                            }) == got.host_str().map(|h| {
                                h.to_ascii_lowercase()
                            })
                            && port(&want) == port(&got)
                            && want.path() == got.path()
                            && want.query() == got.query();
                    }
                }
                if pattern.contains('*') {
                    glob_match(pattern, url)
                } else {
                    url.contains(pattern.as_str())
                }
            }
            BidiUrlPattern::Components {
                protocol,
                hostname,
                port,
                pathname,
                search,
            } => {
                let Ok(parsed) = url::Url::parse(url) else {
                    return false;
                };
                // Component normalization (URLPattern):
                // protocol/hostname are case-insensitive and
                // a trailing ":" on protocol is dropped;
                // pathname compares without the leading "/"
                // ("" matches "/"); search compares without
                // the leading "?" ("" matches no query and
                // a bare "?"); port is the explicit port
                // only ("" when absent, default included).
                let part_ci = |want: &Option<String>, got: &str| {
                    match want {
                        None => true,
                        Some(want) => {
                            let want =
                                want.trim_end_matches(':');
                            want.eq_ignore_ascii_case(got)
                                || (want.contains('*')
                                    && glob_match(
                                        &want.to_ascii_lowercase(),
                                        &got.to_ascii_lowercase(),
                                    ))
                        }
                    }
                };
                let part = |want: &Option<String>, got: &str| {
                    match want {
                        None => true,
                        Some(want) => {
                            want == got
                                || (want.contains('*')
                                    && glob_match(want, got))
                        }
                    }
                };
                part_ci(protocol, parsed.scheme())
                    && part_ci(
                        hostname,
                        parsed.host_str().unwrap_or(""),
                    )
                    && part(
                        port,
                        &parsed
                            .port()
                            .map(|p| p.to_string())
                            .unwrap_or_default(),
                    )
                    && part(
                        &pathname.as_ref().map(|want| {
                            // URLPattern pathname may carry
                            // its leading "/" ("/data" ==
                            // "data", "/" == "").
                            want.strip_prefix('/')
                                .unwrap_or(want)
                                .to_string()
                        }),
                        parsed.path().trim_start_matches('/'),
                    )
                    && part(
                        &search.as_ref().map(|want| {
                            want.strip_prefix('?')
                                .unwrap_or(want)
                                .to_string()
                        }),
                        parsed.query().unwrap_or(""),
                    )
            }
        }
    }
}

/// A request paused by a BiDi intercept, awaiting
/// continueRequest/failRequest/provideResponse from the client.
pub struct PausedRequest {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub resource_type: String,
    pub body: Option<Vec<u8>>,
    pub intercepts: Vec<String>,
    /// BiDi phase that paused: beforeRequestSent /
    /// responseStarted / authRequired (round 5k).
    pub phase: String,
    pub response_status: Option<u16>,
    pub response_headers: HashMap<String, String>,
    pub challenge: Option<String>,
    /// Paused for CDP Fetch (round 5k) as well as / instead of BiDi.
    pub cdp: bool,
    /// Owning top-level browsing context + user context, when
    /// the driver registered the page (BiDi event scoping).
    pub context: String,
    pub user_context: String,
    pub resolver: obscura_browser::InterceptResolver,
}

/// One CDP Fetch paused-request notification for the CDP serve
/// loop (round 5k): Fetch.requestPaused / Fetch.authRequired.
#[derive(Debug, Clone)]
pub struct CdpPausedEvent {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub resource_type: String,
    pub phase: String,
    pub response_status: Option<u16>,
    pub response_headers: HashMap<String, String>,
    pub challenge: Option<String>,
}

pub struct InterceptState {
    pub rules: Vec<InterceptRule>,
    pub enabled: bool,
    /// BiDi intercepts + paused requests (round 5h).
    pub bidi_intercepts: Vec<BidiIntercept>,
    pub bidi_paused: HashMap<String, PausedRequest>,
    /// Engine page id -> (top-level context, user context),
    /// registered by the driver per window so intercept
    /// scoping and paused-event context are exact per tab.
    pub page_contexts: HashMap<String, (String, String)>,
    /// Paused-request notifications for the BiDi event poller:
    /// (request_id, url, method, headers, resource_type, body,
    /// intercept ids, phase, response status, response headers,
    /// auth challenge, context, user context). Drained by the
    /// driver.
    pub bidi_paused_events: Vec<(
        String,
        String,
        String,
        HashMap<String, String>,
        String,
        Option<Vec<u8>>,
        Vec<String>,
        String,
        Option<u16>,
        HashMap<String, String>,
        Option<String>,
        String,
        String,
    )>,
    next_bidi_intercept: u64,
    /// CDP Fetch.enable patterns (round 5k):
    /// (urlPattern, requestStage "Request"/"Response").
    pub cdp_fetch_patterns: Vec<(String, String)>,
    pub cdp_fetch_handle_auth: bool,
    pub cdp_paused_events: Vec<CdpPausedEvent>,
    pub offline: bool,
    pub latency_ms: u64,
    /// Bandwidth throttle, bytes/sec; 0 = unlimited (round 5).
    /// Synced into the engine HTTP client, which paces download
    /// chunk delivery and upload sends for real.
    pub download_bps: u64,
    pub upload_bps: u64,
    pub log: Vec<Value>,
    next_rule: u64,
}

impl Default for InterceptState {
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            enabled: false,
            offline: false,
            latency_ms: 0,
            download_bps: 0,
            upload_bps: 0,
            log: Vec::new(),
            next_rule: 1,
            bidi_intercepts: Vec::new(),
            bidi_paused: HashMap::new(),
            page_contexts: HashMap::new(),
            bidi_paused_events: Vec::new(),
            next_bidi_intercept: 1,
            cdp_fetch_patterns: Vec::new(),
            cdp_fetch_handle_auth: false,
            cdp_paused_events: Vec::new(),
        }
    }
}

impl InterceptState {
    /// Interception must be wired into the engine when rules exist
    /// or network conditions need it (offline/latency).
    pub fn needs_engine(&self) -> bool {
        self.enabled || self.offline || self.latency_ms > 0
            || self.download_bps > 0 || self.upload_bps > 0
            || !self.bidi_intercepts.is_empty()
            || !self.cdp_fetch_patterns.is_empty()
            || self.cdp_fetch_handle_auth
    }

    pub fn add_bidi_intercept(
        &mut self,
        phases: Vec<String>,
        url_patterns: Vec<BidiUrlPattern>,
        contexts: Vec<String>,
        user_contexts: Vec<String>,
    ) -> String {
        let id = format!("intercept-{}", self.next_bidi_intercept);
        self.next_bidi_intercept += 1;
        self.bidi_intercepts.push(BidiIntercept {
            id: id.clone(),
            phases,
            url_patterns,
            contexts,
            user_contexts,
        });
        self.enabled = true;
        id
    }

    /// Engine phase mask from the registered BiDi intercepts
    /// (round 5k). Before-request pauses also serve the driver's
    /// own rules, so that bit is always set while wired.
    pub fn phase_mask(&self) -> u8 {
        let mut mask = obscura_browser::INTERCEPT_PHASE_BEFORE_REQUEST;
        for (_, stage) in &self.cdp_fetch_patterns {
            if stage == "Response" {
                mask |=
                    obscura_browser::INTERCEPT_PHASE_RESPONSE_STARTED;
            }
        }
        if self.cdp_fetch_handle_auth {
            mask |= obscura_browser::INTERCEPT_PHASE_AUTH_REQUIRED;
        }
        for intercept in &self.bidi_intercepts {
            for phase in &intercept.phases {
                match phase.as_str() {
                    "responseStarted" => {
                        mask |= obscura_browser::INTERCEPT_PHASE_RESPONSE_STARTED;
                    }
                    "authRequired" => {
                        mask |= obscura_browser::INTERCEPT_PHASE_AUTH_REQUIRED;
                    }
                    _ => {}
                }
            }
        }
        mask
    }

    pub fn remove_bidi_intercept(&mut self, id: &str) -> bool {
        let before = self.bidi_intercepts.len();
        self.bidi_intercepts.retain(|i| i.id != id);
        self.bidi_intercepts.len() != before
    }

    fn cdp_fetch_matches(&self, url: &str, phase: &str) -> bool {
        let pattern_matches = |pattern: &str| {
            pattern.is_empty()
                || pattern == "*"
                || glob_match(pattern, url)
        };
        match phase {
            "beforeRequestSent" => self
                .cdp_fetch_patterns
                .iter()
                .any(|(pattern, stage)| {
                    stage == "Request" && pattern_matches(pattern)
                }),
            "responseStarted" => self
                .cdp_fetch_patterns
                .iter()
                .any(|(pattern, stage)| {
                    stage == "Response" && pattern_matches(pattern)
                }),
            "authRequired" => {
                self.cdp_fetch_handle_auth
                    && (self.cdp_fetch_patterns.is_empty()
                        || self
                            .cdp_fetch_patterns
                            .iter()
                            .any(|(pattern, _)| pattern_matches(pattern)))
            }
            _ => false,
        }
    }

    fn matching_bidi_intercepts(
        &self,
        url: &str,
        phase: &str,
        context: Option<&(String, String)>,
    ) -> Vec<String> {
        self.bidi_intercepts
            .iter()
            .filter(|intercept| {
                if !intercept.phases.iter().any(|p| p == phase) {
                    return false;
                }
                // Context/user-context scope: an intercept
                // scoped to other contexts never pauses this
                // request. A child-context id addresses its
                // owning top-level window ("<handle>#<n>").
                if !intercept.contexts.is_empty() {
                    let Some((owner, _)) = context else {
                        return false;
                    };
                    let in_scope =
                        intercept.contexts.iter().any(|scoped| {
                            scoped == owner
                                || scoped
                                    .strip_prefix(owner.as_str())
                                    .is_some_and(|rest| {
                                        rest.starts_with('#')
                                    })
                        });
                    if !in_scope {
                        return false;
                    }
                }
                if !intercept.user_contexts.is_empty() {
                    let Some((_, user)) = context else {
                        return false;
                    };
                    if !intercept.user_contexts.contains(user) {
                        return false;
                    }
                }
                intercept.url_patterns.is_empty()
                    || intercept
                        .url_patterns
                        .iter()
                        .any(|pattern| pattern.matches(url))
            })
            .map(|intercept| intercept.id.clone())
            .collect()
    }

    pub fn add_rule(&mut self, mut rule: InterceptRule) -> String {
        if rule.id.is_empty() {
            rule.id = format!("rule-{}", self.next_rule);
            self.next_rule += 1;
        }
        let id = rule.id.clone();
        self.rules.retain(|r| r.id != id);
        self.rules.push(rule);
        self.enabled = true;
        id
    }

    fn record(&mut self, entry: Value) {
        if self.log.len() >= 500 {
            self.log.drain(0..100);
        }
        self.log.push(entry);
    }
}

/// Resolve one intercepted request against the shared state.
/// Runs on the page's resolver thread, never on the session thread,
/// so a delayed/blocked request cannot wedge command handling.
fn resolve_intercepted(
    state: Arc<Mutex<InterceptState>>,
    request: obscura_browser::InterceptedRequest,
) {
    use obscura_browser::InterceptResolution;
    // BiDi intercept (round 5h): pause and hand the decision to
    // the client. The resolver thread returns immediately; the
    // request stays paused until continue/fail/provide, with a
    // safety timeout so a vanished client cannot wedge the page.
    {
        let mut guard = state.lock().unwrap();
        let phase_name = request.phase.name().to_string();
        let page_context =
            guard.page_contexts.get(&request.page_id).cloned();
        let intercepts = guard.matching_bidi_intercepts(
            &request.url,
            &phase_name,
            page_context.as_ref(),
        );
        let cdp_match =
            guard.cdp_fetch_matches(&request.url, &phase_name);
        if (!intercepts.is_empty() || cdp_match) && !guard.offline {
            let (response_status, response_headers, challenge) =
                match &request.phase {
                    obscura_browser::InterceptPhase::BeforeRequest => {
                        (None, HashMap::new(), None)
                    }
                    obscura_browser::InterceptPhase::ResponseStarted {
                        status,
                        headers,
                    } => (Some(*status), headers.clone(), None),
                    obscura_browser::InterceptPhase::AuthRequired {
                        status,
                        headers,
                        challenge,
                    } => (
                        Some(*status),
                        headers.clone(),
                        Some(challenge.clone()),
                    ),
                };
            let request_id = request.request_id.clone();
            if !intercepts.is_empty() {
                guard.bidi_paused_events.push((
                    request_id.clone(),
                    request.url.clone(),
                    request.method.clone(),
                    request.headers.clone(),
                    request.resource_type.clone(),
                    request.body.clone(),
                    intercepts.clone(),
                    phase_name.clone(),
                    response_status,
                    response_headers.clone(),
                    challenge.clone(),
                    page_context
                        .as_ref()
                        .map(|(context, _)| context.clone())
                        .unwrap_or_default(),
                    page_context
                        .as_ref()
                        .map(|(_, user)| user.clone())
                        .unwrap_or_else(|| "default".to_string()),
                ));
            }
            if cdp_match {
                guard.cdp_paused_events.push(CdpPausedEvent {
                    request_id: request_id.clone(),
                    url: request.url.clone(),
                    method: request.method.clone(),
                    headers: request.headers.clone(),
                    body: request.body.clone(),
                    resource_type: request.resource_type.clone(),
                    phase: phase_name.clone(),
                    response_status,
                    response_headers: response_headers.clone(),
                    challenge: challenge.clone(),
                });
            }
            guard.bidi_paused.insert(
                request_id.clone(),
                PausedRequest {
                    request_id: request_id.clone(),
                    url: request.url.clone(),
                    method: request.method.clone(),
                    headers: request.headers.clone(),
                    resource_type: request.resource_type.clone(),
                    body: request.body.clone(),
                    intercepts,
                    phase: phase_name,
                    response_status,
                    response_headers,
                    challenge,
                    cdp: cdp_match,
                    context: page_context
                        .as_ref()
                        .map(|(context, _)| context.clone())
                        .unwrap_or_default(),
                    user_context: page_context
                        .as_ref()
                        .map(|(_, user)| user.clone())
                        .unwrap_or_else(|| "default".to_string()),
                    resolver: request.resolver,
                },
            );
            drop(guard);
            let state = state.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(120));
                let paused = {
                    let mut guard = state.lock().unwrap();
                    guard.bidi_paused.remove(&request_id)
                };
                if let Some(paused) = paused {
                    let resolution = match paused.phase.as_str() {
                        "responseStarted" => {
                            InterceptResolution::ContinueResponse {
                                status: None,
                                headers: None,
                            }
                        }
                        "authRequired" => {
                            InterceptResolution::CancelAuth
                        }
                        _ => InterceptResolution::Continue {
                            url: None,
                            method: None,
                            headers: None,
                            body: None,
                        },
                    };
                    let _ = paused.resolver.send(resolution);
                }
            });
            return;
        }
    }
    // Response/auth pauses with no matching BiDi intercept are
    // released immediately; driver rules/offline only govern the
    // before-request phase.
    match request.phase {
        obscura_browser::InterceptPhase::ResponseStarted { .. } => {
            let _ = request.resolver.send(
                InterceptResolution::ContinueResponse {
                    status: None,
                    headers: None,
                },
            );
            return;
        }
        obscura_browser::InterceptPhase::AuthRequired { .. } => {
            let _ = request
                .resolver
                .send(InterceptResolution::CancelAuth);
            return;
        }
        obscura_browser::InterceptPhase::BeforeRequest => {}
    }
    let (offline, latency_ms, matched) = {
        let guard = state.lock().unwrap();
        let matched = guard
            .rules
            .iter()
            .find(|rule| rule.matches(&request.url, &request.method, &request.resource_type))
            .cloned();
        (guard.offline, guard.latency_ms, matched)
    };
    let mut action_name = "continue";
    let mut rule_id: Option<String> = None;
    let replacement_body: Option<Vec<u8>> = match &matched {
        Some(rule) => match &rule.action {
            InterceptAction::ModifyBody { body, .. } => Some(body.clone()),
            _ => None,
        },
        None => None,
    };
    let resolution = if offline {
        action_name = "offline";
        InterceptResolution::Fail {
            reason: "InternetDisconnected".to_string(),
        }
    } else if let Some(rule) = matched {
        rule_id = Some(rule.id.clone());
        action_name = rule.action_name();
        match rule.action {
            InterceptAction::Block { reason } => InterceptResolution::Fail { reason },
            InterceptAction::Mock {
                status,
                headers,
                body,
            } => InterceptResolution::Fulfill {
                status,
                headers: headers.into_iter().collect(),
                body: String::from_utf8_lossy(&body).into_owned(),
                body_base64: base64_encode(&body),
            },
            InterceptAction::ModifyHeaders { headers } => {
                let mut merged = request.headers.clone();
                for (name, value) in headers {
                    merged.retain(|k, _| !k.eq_ignore_ascii_case(&name));
                    if let Some(value) = value {
                        merged.insert(name, value);
                    }
                }
                InterceptResolution::Continue {
                    url: None,
                    method: None,
                    headers: Some(merged),
                    body: None,
                }
            }
            InterceptAction::Redirect { url } => InterceptResolution::Continue {
                url: Some(url),
                method: None,
                headers: None,
                body: None,
            },
            InterceptAction::ModifyBody { body, headers } => {
                let merged = if headers.is_empty() {
                    None
                } else {
                    let mut merged = request.headers.clone();
                    for (name, value) in headers {
                        merged.retain(|k, _| !k.eq_ignore_ascii_case(&name));
                        if let Some(value) = value {
                            merged.insert(name, value);
                        }
                    }
                    Some(merged)
                };
                InterceptResolution::Continue {
                    url: None,
                    method: None,
                    headers: merged,
                    body: Some(body),
                }
            }
            InterceptAction::Delay { delay_ms } => {
                std::thread::sleep(Duration::from_millis(delay_ms.min(60_000)));
                InterceptResolution::Continue {
                    url: None,
                    method: None,
                    headers: None,
                    body: None,
                }
            }
        }
    } else {
        InterceptResolution::Continue {
            url: None,
            method: None,
            headers: None,
            body: None,
        }
    };
    if latency_ms > 0 && !offline {
        std::thread::sleep(Duration::from_millis(latency_ms.min(60_000)));
    }
    {
        let mut guard = state.lock().unwrap();
        guard.record(json!({
            "requestId": request.request_id,
            "url": request.url,
            "method": request.method,
            "resourceType": request.resource_type,
            "headers": request.headers,
            "action": action_name,
            "ruleId": rule_id,
            "requestBodyKnown": request.body.is_some(),
            "requestBody": request.body.as_ref()
                .map(|b| json!(String::from_utf8_lossy(b))).unwrap_or(Value::Null),
            "requestBodySize": request.body.as_ref().map(|b| b.len()),
            "replacementBody": replacement_body.as_ref()
                .map(|b| json!(String::from_utf8_lossy(b))).unwrap_or(Value::Null),
            "replacementBodySize": replacement_body.as_ref().map(|b| b.len()),
            "atUnixMs": now_unix_ms(),
        }));
    }
    let _ = request.resolver.send(resolution);
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Proxy URL (`http://`, `https://`, `socks5://`...). Validated at
    /// launch; an invalid proxy fails launch, and a dead proxy fails
    /// navigation. There is never a silent direct fallback.
    pub proxy: Option<String>,
    pub user_agent: Option<String>,
    /// Allow navigating to loopback / RFC1918 / link-local addresses.
    /// Off by default (SSRF guard); the driver only enables it when the
    /// operator started it with `--allow-private-network`.
    pub allow_private_network: bool,
    /// Allow operator-driven navigation to `file://` URLs (read-only
    /// local file load; round 7 task 4). Off by default: a client
    /// that can create a session must not be able to read arbitrary
    /// files off the driver host unless the operator opted in. The
    /// driver enables it with `--allow-file-access`, or when
    /// `--allow-private-network` (the local-testing opt-in) is on
    /// and the session did not opt back out. Deliberately separate
    /// from `allow_private_network`: file access is a local
    /// file-system read, private-network is the SSRF gate, and
    /// enabling one must not silently enable the other in the
    /// engine. A web page can never drive itself into `file://`
    /// regardless of this flag (engine SOP gate).
    pub allow_file_access: bool,
    /// Record request/response exchanges into the capture store.
    pub capture_network: bool,
    pub viewport: (f32, f32),
    /// W3C `unhandledPromptBehavior`: "dismiss and notify" (default),
    /// "accept and notify", "dismiss", "accept", or "ignore". The
    /// prompt always stays open (freezing page JS) when it appears;
    /// the driver applies this behavior when the next command
    /// arrives while it is open.
    pub unhandled_prompt_behavior: String,
    /// BiDi `userPromptHandler` accept/dismiss: auto-handle the
    /// prompt the moment it opens instead of leaving it for the
    /// next classic command. Only set from that capability, never
    /// from classic `unhandledPromptBehavior`.
    pub prompt_auto_handle: bool,
    /// Effective `beforeunload` prompt handler: "accept"
    /// (default — classic WebDriver always auto-accepts
    /// beforeunload prompts, and it is also the BiDi default),
    /// "dismiss" (cancel the navigation/close), or "ignore"
    /// (leave the prompt open for handleUserPrompt / alert
    /// endpoints; the navigation blocks until handled). Only a
    /// BiDi session's explicit handler moves this off "accept";
    /// the driver enforces that.
    pub beforeunload_handler: String,
    /// Session locale (BCP-47). Applied to `navigator.language(s)`
    /// through the engine, to `Accept-Language`, and as the default
    /// locale of the Intl constructors (real ICU formatting).
    pub locale: Option<String>,
    /// Session IANA timezone. Applied as the default `timeZone` of
    /// `Intl.DateTimeFormat` and to `Date` local-time surfaces; the
    /// engine's ICU/process timezone is process-global and shared by
    /// every session, so it cannot be the carrier.
    pub timezone: Option<String>,
    /// Persistent profile directory (A20): cookies.json +
    /// localStorage/ live here and survive driver restarts.
    pub user_data_dir: Option<PathBuf>,
    /// W3C acceptInsecureCerts (L7). Default false: TLS
    /// verification on. True accepts invalid/self-signed certs
    /// for this session only.
    pub accept_insecure_certs: bool,
    /// Chrome-style `--host-resolver-rules` for this session
    /// (`MAP <pattern> <ip|hostname|~NOTFOUND>`, `EXCLUDE
    /// <pattern>`; comma separated). Resolution still passes the
    /// SSRF deny-set: mapping a name to a private address needs
    /// `allow_private_network`, exactly like system DNS.
    pub host_resolver_rules: Option<String>,
    /// Browser identity version profile (E2): Chrome major or
    /// full version; UA + Client Hints follow.
    pub browser_version: Option<String>,
    /// Browser identity platform (E3): windows|macos|linux|android.
    pub platform: Option<String>,
    /// Emulated screen dimensions (E6), independent of viewport.
    pub screen: Option<(f32, f32)>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            proxy: None,
            user_agent: None,
            allow_private_network: false,
            allow_file_access: false,
            capture_network: true,
            viewport: (1280.0, 720.0),
            unhandled_prompt_behavior: "dismiss and notify".to_string(),
            prompt_auto_handle: false,
            beforeunload_handler: "accept".to_string(),
            locale: None,
            timezone: None,
            user_data_dir: None,
            accept_insecure_certs: false,
            host_resolver_rules: None,
            browser_version: None,
            platform: None,
            screen: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    InvalidArgument(String),
    InvalidSelector(String),
    NoSuchElement(String),
    StaleElement(String),
    NotInteractable(String),
    InvalidElementState(String),
    JavaScript(String),
    ScriptTimeout(String),
    Timeout(String),
    Navigation(String),
    Unsupported(String),
    NoSuchFrame(String),
    NoSuchWindow(String),
    NoSuchAlert(String),
    NoSuchShadowRoot(String),
    MoveTargetOutOfBounds(String),
    UnableToCaptureScreen(String),
    Internal(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (kind, msg) = match self {
            EngineError::InvalidArgument(m) => ("invalid argument", m),
            EngineError::InvalidSelector(m) => ("invalid selector", m),
            EngineError::NoSuchElement(m) => ("no such element", m),
            EngineError::StaleElement(m) => ("stale element reference", m),
            EngineError::NotInteractable(m) => ("element not interactable", m),
            EngineError::InvalidElementState(m) => ("invalid element state", m),
            EngineError::JavaScript(m) => ("javascript error", m),
            EngineError::ScriptTimeout(m) => ("script timeout", m),
            EngineError::Timeout(m) => ("timeout", m),
            EngineError::Navigation(m) => ("navigation error", m),
            EngineError::Unsupported(m) => ("unsupported operation", m),
            EngineError::NoSuchFrame(m) => ("no such frame", m),
            EngineError::NoSuchWindow(m) => ("no such window", m),
            EngineError::NoSuchAlert(m) => ("no such alert", m),
            EngineError::NoSuchShadowRoot(m) => ("no such shadow root", m),
            EngineError::MoveTargetOutOfBounds(m) => ("move target out of bounds", m),
            EngineError::UnableToCaptureScreen(m) => ("unable to capture screen", m),
            EngineError::Internal(m) => ("internal error", m),
        };
        write!(f, "{kind}: {msg}")
    }
}

impl std::error::Error for EngineError {}

pub type Result<T> = std::result::Result<T, EngineError>;

/// Where a locator search starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindScope {
    Document,
    Element(String),
    Shadow(String),
}

/// How a frame switch addresses its target (W3C `POST /frame` id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameTarget {
    /// Top-level browsing context.
    Top,
    Index(i64),
    NameOrId(String),
    Element(String),
    /// A child browsing context by id (W3C frame reference):
    /// switch to that frame wherever it sits in the tree.
    Context(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitStrategy {
    Load,
    DomContentLoaded,
    /// W3C pageLoadStrategy "none" (C22): return at document
    /// commit, before parser scripts/subresources. The load
    /// phase finishes on the next settle/command observation.
    None,
}

#[derive(Debug, Clone)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expiry: Option<i64>,
    pub same_site: Option<String>,
    /// CHIPS partitioned cookie, keyed to the current page's site
    /// in the engine jar (round 5). Requires Secure + SameSite=None.
    pub partitioned: bool,
}

impl From<CookieInfo> for Cookie {
    fn from(c: CookieInfo) -> Self {
        Self {
            name: c.name,
            value: c.value,
            domain: c.domain,
            path: c.path,
            secure: c.secure,
            http_only: c.http_only,
            expiry: c.expires,
            same_site: if c.same_site.is_empty() {
                None
            } else {
                Some(c.same_site)
            },
            partitioned: c.partitioned,
        }
    }
}

/// W3C print parameters (centimetres, as the spec sends them).
#[derive(Debug, Clone)]
pub struct PrintOptions {
    pub landscape: bool,
    pub scale: f32,
    pub background: bool,
    pub page_width_cm: f32,
    pub page_height_cm: f32,
    pub margin_top_cm: f32,
    pub margin_bottom_cm: f32,
    pub margin_left_cm: f32,
    pub margin_right_cm: f32,
    /// One-based inclusive ranges; `None` bound = first/last page.
    pub page_ranges: Vec<(Option<usize>, Option<usize>)>,
    /// Header/footer templates (L5) with {pageNumber},
    /// {totalPages}, {date}, {title}, {url} placeholders
    /// (also CDP-style classes are stripped to text).
    pub header_template: Option<String>,
    pub footer_template: Option<String>,
    pub display_header_footer: bool,
    /// W3C shrinkToFit (L5): true fits document width into the
    /// printable area; false prints at scale without fitting
    /// (wide content is clipped at the printable width).
    pub shrink_to_fit: bool,
}

impl Default for PrintOptions {
    fn default() -> Self {
        // W3C defaults: A4-ish 21.59x27.94cm is Letter; spec default
        // page is 21.59 x 27.94, margins 1cm, scale 1.
        Self {
            landscape: false,
            scale: 1.0,
            background: false,
            page_width_cm: 21.59,
            page_height_cm: 27.94,
            margin_top_cm: 1.0,
            margin_bottom_cm: 1.0,
            margin_left_cm: 1.0,
            margin_right_cm: 1.0,
            page_ranges: Vec::new(),
            header_template: None,
            footer_template: None,
            display_header_footer: false,
            shrink_to_fit: true,
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------
// Capture: engine callbacks -> rapidon-capture CaptureStore
// ---------------------------------------------------------------------

struct PendingRequest {
    /// Engine page id that issued the request (round 9):
    /// capture is shared per profile, so without this a
    /// BiDi network event cannot be attributed to its tab.
    page_id: String,
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    resource_type: String,
    body: Option<Vec<u8>>,
    started_at_unix_ms: u64,
    initiator: Option<String>,
    redirect_from: Option<String>,
}

/// Extra per-exchange facts the capture store has no column for
/// (redirect chain / initiator / redirect-from / http version),
/// kept beside it keyed by capture entry id (round 5f).
#[derive(Clone, Default)]
struct ExchangeExtra {
    page_id: String,
    initiator: Option<String>,
    redirect_from: Option<String>,
    redirect_chain: Vec<Value>,
    http_version: String,
}

/// Shared capture state for one browser (one WebDriver session).
/// Completed exchanges live in the `CaptureStore` (HAR export comes
/// from there); requests still in flight are listed as pending.
pub struct CaptureState {
    store: Arc<CaptureStore>,
    pending: Mutex<Vec<PendingRequest>>,
    extras: Mutex<HashMap<u64, ExchangeExtra>>,
    pub enabled: bool,
}

impl CaptureState {
    fn new(enabled: bool) -> Self {
        Self {
            store: Arc::new(CaptureStore::new(CaptureConfig {
                max_entries: 2_000,
                max_body_bytes: Some(256 * 1024),
                ..CaptureConfig::default()
            })),
            pending: Mutex::new(Vec::new()),
            extras: Mutex::new(HashMap::new()),
            enabled,
        }
    }

    pub fn store(&self) -> &Arc<CaptureStore> {
        &self.store
    }

    fn on_request(&self, info: &RequestInfo, page_id: &str) {
        if !self.enabled {
            return;
        }
        let mut pending = self.pending.lock().unwrap();
        if pending.len() >= 2_000 {
            let overflow = pending.len() - 1_999;
            pending.drain(0..overflow);
        }
        pending.push(PendingRequest {
            page_id: page_id.to_string(),
            method: info.method.clone(),
            url: info.url.to_string(),
            headers: info
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            resource_type: format!("{:?}", info.resource_type),
            body: info.body.clone(),
            started_at_unix_ms: now_unix_ms(),
            initiator: info.initiator.clone(),
            redirect_from: info.redirect_from.clone(),
        });
    }

    fn on_response(&self, info: &RequestInfo, response: &EngineResponse, page_id: &str) {
        if !self.enabled {
            return;
        }
        let started = {
            let mut pending = self.pending.lock().unwrap();
            let pos = pending
                .iter()
                .position(|p| {
                    p.page_id == page_id
                        && p.method == info.method
                        && p.url == info.url.to_string()
                })
                .or_else(|| {
                    pending.iter().position(|p| {
                        p.method == info.method
                            && p.url == info.url.to_string()
                    })
                });
            match pos {
                Some(i) => pending.remove(i).started_at_unix_ms,
                None => now_unix_ms(),
            }
        };
        let mime_type = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.split(';').next().unwrap_or(v).trim().to_string());
        let resource_type = match format!("{:?}", info.resource_type).as_str() {
            "Document" => Some(CaptureResourceType::Document),
            "Script" => Some(CaptureResourceType::Script),
            "Stylesheet" => Some(CaptureResourceType::Stylesheet),
            "Image" => Some(CaptureResourceType::Image),
            "Font" => Some(CaptureResourceType::Font),
            "Xhr" => Some(CaptureResourceType::Xhr),
            "Fetch" => Some(CaptureResourceType::Fetch),
            "Download" => Some(CaptureResourceType::Download),
            "Other" => Some(CaptureResourceType::Other),
            _ => None,
        };
        let timings = response.timing.as_ref().map(|t| Timings {
            blocked: t.blocked_ms,
            dns: t.dns_ms,
            connect: t.connect_ms,
            ssl: t.ssl_ms,
            send: t.send_ms,
            wait: t.wait_ms,
            receive: t.receive_ms,
            total: t.total_ms,
        });
        let initiator_url = info
            .initiator
            .clone()
            .or_else(|| info.redirect_from.clone());
        let initiator = initiator_url.as_ref().map(|url| Initiator {
            kind: Some(
                if info.redirect_from.is_some() {
                    "redirect"
                } else if matches!(format!("{:?}", info.resource_type).as_str(), "Document") {
                    "other"
                } else {
                    "script"
                }
                .to_string(),
            ),
            url: Some(url.clone()),
            line: None,
            column: None,
            stack: Vec::new(),
        });
        // Prefer the transport's measured total (sub-ms) over
        // the integer-ms wall-clock difference, which rounded
        // every durationMs/HAR time to a whole millisecond.
        let duration = timings
            .as_ref()
            .and_then(|t| t.total)
            .filter(|total| total.is_finite() && *total >= 0.0)
            .map(|total| Duration::from_secs_f64(total / 1000.0))
            .unwrap_or_else(|| {
                Duration::from_millis(
                    now_unix_ms().saturating_sub(started))
            });
        let entry_id = self.store.record_with_initiator(ExchangeRecord {
            started_at_unix_ms: started,
            duration,
            request: RecordedRequest {
                method: info.method.clone(),
                url: info.url.to_string(),
                headers: info
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                // Exact request body from the engine callbacks
                // (round 5); None only where the producer does not
                // know it, never fabricated.
                body: info.body.clone(),
                body_truncated: false,
            },
            response: Some(RecordedResponse {
                status: response.status,
                http_version: response.http_version.clone(),
                url: response.url.to_string(),
                headers: response
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                body: Some(response.body.clone()),
                body_truncated: false,
                mime_type,
            }),
            error: None,
        }, ExchangeMeta {
            resource_type,
            timings,
            request_body_known: info.body.is_some(),
            comment: None,
        }, initiator);
        if let Some(id) = entry_id {
            let mut extras = self.extras.lock().unwrap();
            if extras.len() >= 2_000 {
                extras.clear();
            }
            extras.insert(id, ExchangeExtra {
                page_id: page_id.to_string(),
                initiator: initiator_url.clone(),
                redirect_from: info.redirect_from.clone(),
                redirect_chain: response
                    .redirect_chain
                    .iter()
                    .map(|hop| json!({
                        "url": hop.url,
                        "status": hop.status,
                        "location": hop.location,
                        "headers": Self::headers_object(&hop.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>()),
                        "durationMs": hop.duration_ms,
                    }))
                    .collect(),
                http_version: response.http_version.clone(),
            });
        }
    }

    /// Record a failed exchange (round 9): the request was
    /// attempted and failed before a complete response.
    /// Headers/body/start come from the pending request when
    /// fire_request observed it; otherwise from the error
    /// callback's own info. This is what makes BiDi
    /// network.fetchError (and beforeRequestSent for the
    /// failed request) exist at all.
    fn on_error(&self, info: &RequestInfo, error: &str, page_id: &str) {
        if !self.enabled {
            return;
        }
        let pending = {
            let mut pending = self.pending.lock().unwrap();
            let pos = pending
                .iter()
                .position(|p| {
                    p.page_id == page_id
                        && p.method == info.method
                        && p.url == info.url.to_string()
                })
                .or_else(|| {
                    pending.iter().position(|p| {
                        p.method == info.method
                            && p.url == info.url.to_string()
                    })
                });
            pos.map(|i| pending.remove(i))
        };
        let (started, headers, body, initiator_url, redirect_from) =
            match &pending {
                Some(p) => (
                    p.started_at_unix_ms,
                    p.headers.clone(),
                    p.body.clone(),
                    p.initiator.clone().or_else(|| info.initiator.clone()),
                    p.redirect_from.clone(),
                ),
                None => (
                    now_unix_ms(),
                    info.headers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    info.body.clone(),
                    info.initiator.clone(),
                    info.redirect_from.clone(),
                ),
            };
        let resource_type = match format!("{:?}", info.resource_type).as_str() {
            "Document" => Some(CaptureResourceType::Document),
            "Script" => Some(CaptureResourceType::Script),
            "Stylesheet" => Some(CaptureResourceType::Stylesheet),
            "Image" => Some(CaptureResourceType::Image),
            "Font" => Some(CaptureResourceType::Font),
            "Xhr" => Some(CaptureResourceType::Xhr),
            "Fetch" => Some(CaptureResourceType::Fetch),
            "Download" => Some(CaptureResourceType::Download),
            "Other" => Some(CaptureResourceType::Other),
            _ => None,
        };
        let initiator = initiator_url.as_ref().map(|url| Initiator {
            kind: Some(
                if redirect_from.is_some() {
                    "redirect"
                } else if matches!(
                    format!("{:?}", info.resource_type).as_str(),
                    "Document"
                ) {
                    "other"
                } else {
                    "script"
                }
                .to_string(),
            ),
            url: Some(url.clone()),
            line: None,
            column: None,
            stack: Vec::new(),
        });
        let entry_id = self.store.record_with_initiator(
            ExchangeRecord {
                started_at_unix_ms: started,
                duration: Duration::from_millis(
                    now_unix_ms().saturating_sub(started),
                ),
                request: RecordedRequest {
                    method: info.method.clone(),
                    url: info.url.to_string(),
                    headers,
                    body: body.clone(),
                    body_truncated: false,
                },
                response: None,
                error: Some(error.to_string()),
            },
            ExchangeMeta {
                resource_type,
                timings: None,
                request_body_known: body.is_some(),
                comment: None,
            },
            initiator,
        );
        if let Some(id) = entry_id {
            let mut extras = self.extras.lock().unwrap();
            if extras.len() >= 2_000 {
                extras.clear();
            }
            extras.insert(
                id,
                ExchangeExtra {
                    page_id: page_id.to_string(),
                    initiator: initiator_url,
                    redirect_from,
                    redirect_chain: Vec::new(),
                    http_version: String::new(),
                },
            );
        }
    }

    /// Engine page id that issued capture entry `id`, when
    /// recorded (round 9 network-event attribution).
    pub fn page_id_for_entry(&self, id: u64) -> Option<String> {
        self.extras
            .lock()
            .unwrap()
            .get(&id)
            .map(|extra| extra.page_id.clone())
            .filter(|page_id| !page_id.is_empty())
    }

    /// Record an anchor download that did not go through the
    /// transport callbacks (data:/blob:/mock interception) as a
    /// capture exchange (round 5h). HTTP downloads flow through
    /// the callbacks instead and land here via on_response.
    pub fn record_download(
        &self,
        url: &str,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        initiator: Option<String>,
    ) {
        if !self.enabled {
            return;
        }
        let Ok(parsed) = url::Url::parse(url) else {
            return;
        };
        let info = RequestInfo {
            url: parsed.clone(),
            method: "GET".to_string(),
            headers: HashMap::new(),
            resource_type: obscura_net::ResourceType::Download,
            body: Some(Vec::new()),
            initiator,
            redirect_from: None,
        };
        self.on_request(&info, "");
        let response = EngineResponse {
            url: parsed,
            status,
            headers: headers.into_iter().collect(),
            body,
            redirected_from: Vec::new(),
            redirect_chain: Vec::new(),
            timing: None,
            http_version: String::new(),
        };
        self.on_response(&info, &response, "");
    }

    pub fn clear(&self) {
        self.store.clear();
        self.pending.lock().unwrap().clear();
        self.extras.lock().unwrap().clear();
    }

    fn extra_json(&self, id: u64) -> (Value, Value, Value, Value) {
        match self.extras.lock().unwrap().get(&id) {
            Some(extra) => (
                json!(extra.initiator),
                json!(extra.redirect_from),
                Value::Array(extra.redirect_chain.clone()),
                json!(extra.http_version),
            ),
            None => (Value::Null, Value::Null, json!([]), json!("")),
        }
    }

    fn timings_json(timings: &Option<Timings>) -> Value {
        match timings {
            Some(t) => json!({
                "blockedMs": t.blocked, "dnsMs": t.dns,
                "connectMs": t.connect, "sslMs": t.ssl,
                "sendMs": t.send, "waitMs": t.wait,
                "receiveMs": t.receive, "totalMs": t.total,
            }),
            None => Value::Null,
        }
    }

    fn headers_object(pairs: &[(String, String)]) -> Value {
        let mut map = serde_json::Map::new();
        for (k, v) in pairs {
            map.insert(k.clone(), Value::String(v.clone()));
        }
        Value::Object(map)
    }

    /// Captured requests as JSON: completed exchanges first (in capture
    /// order), then still-pending requests marked `"pending": true`.
    pub fn requests_json(&self) -> Value {
        let mut out: Vec<Value> = self
            .store
            .entries()
            .iter()
            .map(|e| {
                let (initiator, redirect_from, redirect_chain, http_version) =
                    self.extra_json(e.id);
                json!({
                    "id": e.id,
                    "method": e.request.method,
                    "url": e.request.url,
                    "resourceType": e.resource_type.as_ref().map(|t| format!("{t:?}")),
                    "initiator": initiator,
                    "redirectFrom": redirect_from,
                    "redirectChain": redirect_chain,
                    "httpVersion": http_version,
                    "timings": Self::timings_json(&e.timings),
                    "headers": Self::headers_object(
                        &e.request.headers.iter()
                            .map(|h| (h.name.clone(), h.value.clone()))
                            .collect::<Vec<_>>()),
                    "body": e.request.body.as_ref()
                        .map(|b| json!(b.text_lossy())).unwrap_or(Value::Null),
                    "bodySize": e.request.body.as_ref().map(|b| b.original_size.unwrap_or(b.stored_size)),
                    "bodyTruncated": e.request.body.as_ref().map(|b| b.truncated),
                    "startedAtUnixMs": e.started_at_unix_ms,
                    "durationMs": e.duration_ms,
                    "pending": false,
                })
            })
            .collect();
        for p in self.pending.lock().unwrap().iter() {
            out.push(json!({
                "id": Value::Null,
                "method": p.method,
                "url": p.url,
                "headers": Self::headers_object(&p.headers),
                "body": p.body.as_ref()
                    .map(|b| json!(String::from_utf8_lossy(b))).unwrap_or(Value::Null),
                "bodySize": p.body.as_ref().map(|b| b.len()),
                "resourceType": p.resource_type,
                "initiator": p.initiator,
                "redirectFrom": p.redirect_from,
                "startedAtUnixMs": p.started_at_unix_ms,
                "pending": true,
            }));
        }
        Value::Array(out)
    }

    /// Captured responses as JSON (completed exchanges only).
    pub fn responses_json(&self) -> Value {
        let out: Vec<Value> = self
            .store
            .entries()
            .iter()
            .filter_map(|e| {
                let r = e.response.as_ref()?;
                let body = r.body.as_ref().map(|b| b.text_lossy());
                let (initiator, redirect_from, redirect_chain, http_version) =
                    self.extra_json(e.id);
                Some(json!({
                    "initiator": initiator,
                    "redirectFrom": redirect_from,
                    "redirectChain": redirect_chain,
                    "httpVersion": if http_version.as_str() == Some("") {
                        json!(r.http_version)
                    } else { http_version },
                    "timings": Self::timings_json(&e.timings),
                    "resourceType": e.resource_type.as_ref().map(|t| format!("{t:?}")),
                    "id": e.id,
                    "method": e.request.method,
                    "url": r.url,
                    "requestUrl": e.request.url,
                    "status": r.status,
                    "headers": Self::headers_object(
                        &r.headers.iter()
                            .map(|h| (h.name.clone(), h.value.clone()))
                            .collect::<Vec<_>>()),
                    "mimeType": r.mime_type,
                    "body": body,
                    "bodySize": r.body.as_ref().map(|b| b.stored_size),
                    "bodyTruncated": r.body.as_ref().map(|b| b.truncated).unwrap_or(false),
                    "startedAtUnixMs": e.started_at_unix_ms,
                    "durationMs": e.duration_ms,
                }))
            })
            .collect();
        Value::Array(out)
    }

    /// HAR 1.2 document (from rapidon-capture) as a JSON value.
    /// Record one live WebSocket event from the engine socket
    /// client (round 5) into the capture store.
    fn on_websocket(&self, info: &WebSocketEventInfo) {
        if !self.enabled {
            return;
        }
        let message_type = match info.message_type.as_deref() {
            Some("binary") => WebSocketMessageType::Binary,
            _ => WebSocketMessageType::Text,
        };
        let event = match info.kind.as_str() {
            "open" => {
                let mut e = WebSocketEvent::open(
                    info.connection_id.clone(),
                    info.timestamp_unix_ms,
                    info.url.clone(),
                );
                if let Some(protocol) = &info.protocol {
                    e = e.with_protocol(protocol.clone());
                }
                e
            }
            "message_sent" => WebSocketEvent::message_sent(
                info.connection_id.clone(),
                info.timestamp_unix_ms,
                message_type,
                info.payload.clone().unwrap_or_default(),
            )
            .with_url(info.url.clone()),
            "message_received" => WebSocketEvent::message_received(
                info.connection_id.clone(),
                info.timestamp_unix_ms,
                message_type,
                info.payload.clone().unwrap_or_default(),
            )
            .with_url(info.url.clone()),
            "close" => WebSocketEvent::close(
                info.connection_id.clone(),
                info.timestamp_unix_ms,
                info.close_code,
                info.close_reason.clone(),
            )
            .with_url(info.url.clone()),
            _ => return,
        };
        self.store.record_websocket_event(event);
    }

    /// Captured WebSocket events as JSON (live engine feed).
    pub fn websocket_json(&self) -> Value {
        serde_json::from_str(&self.store.export_websocket_json())
            .unwrap_or_else(|_| json!({"format": "rapidon-websocket/1", "events": []}))
    }

    pub fn har_json(&self) -> Value {
        serde_json::from_str(&self.store.export_har()).unwrap_or_else(|_| json!({}))
    }
}

// ---------------------------------------------------------------------
// Modal dialogs (round 5): page JS freezes in the engine's dialog
// handler until the dialog is resolved through this shared state.
// The handle is deliberately usable from any thread: the session
// thread is the one blocked in page JS, so alert commands must be
// served off that thread (see docs/round5-a.md).
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PendingDialog {
    pub kind: String,
    pub message: String,
    pub default_value: String,
    /// Driver context label that owns the prompt (window handle,
    /// or handle/frame-N for a child frame).
    pub owner: String,
}

/// One dialog lifecycle entry for prompts that never stay
/// pending (auto-handled beforeunload accept/dismiss, BiDi
/// userPromptHandler auto-handle): the driver drains these into
/// BiDi userPromptOpened/Closed events, which a pending-only
/// poll could never observe.
#[derive(Debug, Clone)]
pub struct DialogLogEvent {
    pub opened: bool,
    pub kind: String,
    pub message: String,
    pub owner: String,
    /// Effective handler name ("accept" / "dismiss" / "ignore").
    pub handler: String,
    pub accepted: bool,
}

struct DialogInner {
    behavior: String,
    beforeunload_handler: String,
    event_log: Vec<DialogLogEvent>,
    /// BiDi `userPromptHandler` accept/dismiss auto-handles the
    /// prompt the moment it opens. Classic
    /// `unhandledPromptBehavior` never does: the prompt stays open
    /// (freezing page JS) and the behavior is applied by the driver
    /// when the *next* command arrives (W3C "handle user prompts":
    /// accept/dismiss resolve then run the command, the notify
    /// variants resolve then fail it with `unexpected alert open`,
    /// `ignore` fails it and leaves the prompt open).
    auto_handle: bool,
    pending: Option<PendingDialog>,
    /// A dialog handler call is in progress (page JS frozen in it),
    /// even after `pending` was taken by `resolve`. A second dialog
    /// from another thread must queue behind it, never overwrite
    /// the first one's resolution.
    active: bool,
    entered_text: Option<String>,
    resolution: Option<bool>,
    /// Dialogs opened so far; lets `execute_async` notice that a
    /// prompt aborted it instead of polling to the script timeout.
    opened_count: u64,
}

pub struct DialogState {
    inner: Mutex<DialogInner>,
    resolved: Condvar,
}

/// Shared dialog handle for one browser/session.
pub type DialogHandle = Arc<DialogState>;

impl DialogState {
    fn new(behavior: &str, auto_handle: bool, beforeunload_handler: &str) -> Self {
        Self {
            inner: Mutex::new(DialogInner {
                behavior: behavior.to_string(),
                beforeunload_handler: beforeunload_handler.to_string(),
                event_log: Vec::new(),
                auto_handle,
                pending: None,
                active: false,
                entered_text: None,
                resolution: None,
                opened_count: 0,
            }),
            resolved: Condvar::new(),
        }
    }

    /// The session's classic `unhandledPromptBehavior`, applied by
    /// the driver at the next command while a prompt is open.
    pub fn behavior(&self) -> String {
        self.inner.lock().unwrap().behavior.clone()
    }

    pub fn opened_count(&self) -> u64 {
        self.inner.lock().unwrap().opened_count
    }

    /// Engine dialog handler. Blocks the calling (V8) thread until
    /// the dialog is resolved through this handle (alert endpoints,
    /// or the driver's unhandled-prompt handling at the next
    /// command). Only a BiDi `userPromptHandler` accept/dismiss
    /// (`auto_handle`) returns at once.
    fn handle(&self, request: obscura_browser::DialogRequest)
        -> obscura_browser::DialogResponse
    {
        self.handle_with_owner(request, "")
    }

    fn handle_with_owner(
        &self,
        request: obscura_browser::DialogRequest,
        owner_label: &str,
    ) -> obscura_browser::DialogResponse {
        let owner = if request.frame_id > 0
            && !owner_label.is_empty()
            && !owner_label.contains("/frame-")
        {
            format!("{owner_label}/frame-{}", request.frame_id)
        } else {
            owner_label.to_string()
        };
        use obscura_browser::DialogResponse;
        let mut inner = self.inner.lock().unwrap();
        while inner.active {
            inner = self.resolved.wait(inner).unwrap();
        }
        inner.opened_count += 1;
        // beforeunload: the handler was decided at session
        // creation (classic always accepts; a BiDi session may
        // dismiss or ignore). Accept/dismiss resolve at once and
        // are logged so BiDi still sees userPromptOpened/Closed;
        // ignore falls through to the pending path below and the
        // navigation blocks until handleUserPrompt resolves it.
        if request.kind == "beforeunload"
            && inner.beforeunload_handler != "ignore"
        {
            let accepted = inner.beforeunload_handler != "dismiss";
            let handler = if accepted { "accept" } else { "dismiss" };
            for opened in [true, false] {
                inner.event_log.push(DialogLogEvent {
                    opened,
                    kind: request.kind.clone(),
                    message: request.message.clone(),
                    owner: owner.clone(),
                    handler: handler.to_string(),
                    accepted,
                });
            }
            if inner.event_log.len() > 1000 {
                let excess = inner.event_log.len() - 1000;
                inner.event_log.drain(..excess);
            }
            return if accepted {
                DialogResponse::Accept(Some(request.default_value))
            } else {
                DialogResponse::Dismiss
            };
        }
        if inner.auto_handle {
            let accepted = inner.behavior == "accept";
            let handler = if accepted { "accept" } else { "dismiss" };
            for opened in [true, false] {
                inner.event_log.push(DialogLogEvent {
                    opened,
                    kind: request.kind.clone(),
                    message: request.message.clone(),
                    owner: owner.clone(),
                    handler: handler.to_string(),
                    accepted,
                });
            }
            if inner.event_log.len() > 1000 {
                let excess = inner.event_log.len() - 1000;
                inner.event_log.drain(..excess);
            }
            return if accepted {
                DialogResponse::Accept(Some(request.default_value))
            } else {
                DialogResponse::Dismiss
            };
        }
        inner.active = true;
        inner.pending = Some(PendingDialog {
            kind: request.kind,
            message: request.message,
            default_value: request.default_value.clone(),
            owner,
        });
        inner.entered_text = None;
        inner.resolution = None;
        while inner.resolution.is_none() {
            inner = self.resolved.wait(inner).unwrap();
        }
        let accepted = inner.resolution.take().unwrap();
        let entered = inner.entered_text.take();
        inner.pending = None;
        inner.active = false;
        self.resolved.notify_all();
        if accepted {
            DialogResponse::Accept(Some(
                entered.unwrap_or(request.default_value),
            ))
        } else {
            DialogResponse::Dismiss
        }
    }

    /// Drain auto-handled dialog lifecycle entries (see
    /// [`DialogLogEvent`]).
    pub fn take_event_log(&self) -> Vec<DialogLogEvent> {
        std::mem::take(&mut self.inner.lock().unwrap().event_log)
    }

    /// Decide a beforeunload prompt raised outside the vendor
    /// navigation gate (child-context navigation, window close
    /// is gated in vendor): same handler semantics as the
    /// dialog-handler path. True = unloading may proceed.
    pub fn beforeunload_decision(&self) -> bool {
        matches!(
            self.handle(obscura_browser::DialogRequest {
                kind: "beforeunload".to_string(),
                message: String::new(),
                default_value: String::new(),
                frame_id: 0,
            }),
            obscura_browser::DialogResponse::Accept(_)
        )
    }

    pub fn beforeunload_handler(&self) -> String {
        self.inner.lock().unwrap().beforeunload_handler.clone()
    }

    pub fn pending(&self) -> Option<PendingDialog> {
        self.inner.lock().unwrap().pending.clone()
    }

    pub fn is_open(&self) -> bool {
        self.inner.lock().unwrap().pending.is_some()
    }

    pub fn accept(&self) -> Result<()> {
        self.resolve(true)
    }

    pub fn dismiss(&self) -> Result<()> {
        self.resolve(false)
    }

    fn resolve(&self, accepted: bool) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        // Take `pending` at resolve time, not when the frozen JS
        // thread wakes: a command arriving in between must see the
        // prompt as closed, never re-apply the unhandled-prompt
        // behavior to (or overwrite the resolution of) a dialog
        // that is already handled.
        if inner.pending.take().is_none() {
            return Err(EngineError::NoSuchAlert("no alert is open".into()));
        }
        inner.resolution = Some(accepted);
        self.resolved.notify_all();
        Ok(())
    }

    pub fn send_text(&self, text: &str) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        match &inner.pending {
            None => Err(EngineError::NoSuchAlert("no alert is open".into())),
            // W3C send alert text: a non-prompt dialog is
            // `element not interactable`, not invalid element state.
            Some(dialog) if dialog.kind != "prompt" => Err(
                EngineError::NotInteractable(format!(
                    "cannot send text to a {} dialog", dialog.kind
                )),
            ),
            Some(_) => {
                inner.entered_text = Some(text.to_string());
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------
// Browser
// ---------------------------------------------------------------------

static NEXT_BROWSER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// One isolated browsing profile: its own cookie jar, storage and
/// capture store. Cheap to create; pages are created from it.
pub struct Browser {
    context: Arc<BrowserContext>,
    capture: Arc<CaptureState>,
    config: EngineConfig,
    emulation: Arc<Mutex<EmulationState>>,
    intercept: Arc<Mutex<InterceptState>>,
    dialogs: DialogHandle,
}

impl Browser {
    pub fn launch(config: EngineConfig) -> Result<Self> {
        if let Some(proxy) = &config.proxy {
            obscura_net::validate_proxy_url(proxy).map_err(|e| {
                EngineError::InvalidArgument(format!(
                    "invalid proxy {:?}: {e}",
                    redact_proxy_url(proxy)
                ))
            })?;
        }
        if let Some(locale) = &config.locale {
            validate_locale(locale)?;
        }
        if let Some(timezone) = &config.timezone {
            validate_timezone(timezone)?;
        }
        let id = NEXT_BROWSER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(dir) = &config.user_data_dir {
            std::fs::create_dir_all(dir).map_err(|e| {
                EngineError::InvalidArgument(format!(
                    "cannot create user-data-dir {}: {e}",
                    dir.display()
                ))
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    dir,
                    std::fs::Permissions::from_mode(0o700),
                );
            }
        }
        let mut context = BrowserContext::with_storage_and_network(
            format!("rapidon-{id}"),
            config.proxy.clone(),
            false, // stealth off: RAPIDON makes no undetectable claims
            config.user_agent.clone(),
            config.user_data_dir.clone(),
            config.allow_private_network,
        );
        if config.platform.is_some() || config.browser_version.is_some() {
            context
                .set_identity(
                    config.platform.as_deref(),
                    config.browser_version.as_deref(),
                )
                .map_err(EngineError::InvalidArgument)?;
        }
        if config.accept_insecure_certs {
            context.set_accept_insecure_certs(true);
        }
        if let Some(rules) = &config.host_resolver_rules {
            context.set_host_resolver_rules(rules.clone());
        }
        if config.allow_file_access {
            context.set_allow_file_access(true);
        }
        tracing::info!(
            target: "rapidon_engine",
            browser_id = id,
            persistent = config.user_data_dir.is_some(),
            accept_insecure_certs = config.accept_insecure_certs,
            "browser launched"
        );
        let emulation = EmulationState {
            locale: config.locale.clone(),
            timezone: config.timezone.clone(),
            ..EmulationState::default()
        };
        let dialogs = Arc::new(DialogState::new(
            &config.unhandled_prompt_behavior,
            config.prompt_auto_handle,
            &config.beforeunload_handler,
        ));
        Ok(Self {
            context: Arc::new(context),
            capture: Arc::new(CaptureState::new(config.capture_network)),
            config,
            dialogs,
            emulation: Arc::new(Mutex::new(emulation)),
            intercept: Arc::new(Mutex::new(InterceptState::default())),
        })
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Persist cookies + localStorage to user-data-dir (A20).
    /// No-op without one. Called on session delete and on
    /// graceful driver shutdown.
    pub fn save_storage(&self) {
        self.context.save_storage();
    }

    pub fn user_agent(&self) -> String {
        self.context.user_agent.clone()
    }

    /// Every cookie in this profile's jar, any domain (round
    /// 100%, C1: BiDi storage partitions address a user
    /// context's jar directly, not the current page's scope).
    pub fn all_cookies(&self) -> Vec<Cookie> {
        self.context
            .cookie_jar
            .get_all_cookies()
            .into_iter()
            .map(Cookie::from)
            .collect()
    }

    /// Insert a cookie straight into this profile's jar
    /// (BiDi storage.setCookie with a partition: the cookie's
    /// domain need not match any open page). Validation of
    /// sameSite/secure matches Page::add_cookie.
    pub fn set_cookie_direct(&self, cookie: &Cookie) -> Result<()> {
        if cookie.domain.is_empty() {
            return Err(EngineError::InvalidArgument(
                "cookie domain must not be empty for a partitioned \
                 setCookie"
                    .into(),
            ));
        }
        if let Some(same_site) = &cookie.same_site {
            match same_site.to_lowercase().as_str() {
                "lax" | "strict" => {}
                "none" if cookie.secure => {}
                "none" => {
                    return Err(EngineError::InvalidArgument(
                        "SameSite=None requires Secure (RFC 6265bis)"
                            .into(),
                    ));
                }
                other => {
                    return Err(EngineError::InvalidArgument(format!(
                        "invalid sameSite {other:?} (Lax, Strict, or None)"
                    )));
                }
            }
        }
        let domain = cookie.domain.trim_start_matches('.');
        let url = url::Url::parse(&format!(
            "{}://{domain}/",
            if cookie.secure { "https" } else { "http" }
        ))
        .map_err(|_| {
            EngineError::InvalidArgument(format!(
                "invalid cookie domain {:?}",
                cookie.domain
            ))
        })?;
        let mut header = format!("{}={}", cookie.name, cookie.value);
        header.push_str(&format!(
            "; Path={}",
            if cookie.path.is_empty() { "/" } else { &cookie.path }
        ));
        header.push_str(&format!("; Domain={domain}"));
        if cookie.secure {
            header.push_str("; Secure");
        }
        if cookie.http_only {
            header.push_str("; HttpOnly");
        }
        if let Some(expiry) = cookie.expiry {
            let now = now_unix_ms() as i64 / 1000;
            header.push_str(&format!("; Max-Age={}", (expiry - now).max(0)));
        }
        if let Some(same_site) = &cookie.same_site {
            header.push_str(&format!("; SameSite={same_site}"));
        }
        self.context.cookie_jar.set_cookie(&header, &url);
        Ok(())
    }

    /// Delete one cookie by name+domain from this profile's jar.
    pub fn delete_cookie_direct(&self, name: &str, domain: &str) {
        self.context.cookie_jar.delete_cookie(name, domain);
    }

    pub fn capture(&self) -> &Arc<CaptureState> {
        &self.capture
    }

    pub fn emulation(&self) -> &Arc<Mutex<EmulationState>> {
        &self.emulation
    }

    pub fn intercept(&self) -> &Arc<Mutex<InterceptState>> {
        &self.intercept
    }

    /// Shared modal-dialog handle. Alert commands must use this
    /// from a thread other than the session thread, which is
    /// blocked inside page JS while a dialog is open.
    pub fn dialog_handle(&self) -> DialogHandle {
        self.dialogs.clone()
    }

    /// A sibling profile for a BiDi user context (round 5h):
    /// fresh cookie jar/storage/capture, shared emulation,
    /// interception and dialog handle with the parent browser.
    /// Ephemeral: a persistent user-data-dir belongs to the
    /// default context only.
    pub fn new_user_context(
        &self,
        accept_insecure_certs: Option<bool>,
        proxy: Option<Option<String>>,
    ) -> Result<Self> {
        let mut config = self.config.clone();
        config.user_data_dir = None;
        if let Some(accept) = accept_insecure_certs {
            config.accept_insecure_certs = accept;
        }
        if let Some(proxy) = proxy {
            if let Some(proxy) = &proxy {
                obscura_net::validate_proxy_url(proxy).map_err(|e| {
                    EngineError::InvalidArgument(format!(
                        "invalid proxy {:?}: {e}",
                        redact_proxy_url(proxy)
                    ))
                })?;
            }
            config.proxy = proxy;
        }
        let id = NEXT_BROWSER_ID
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut context = BrowserContext::with_storage_and_network(
            format!("rapidon-{id}"),
            config.proxy.clone(),
            false,
            config.user_agent.clone(),
            None,
            config.allow_private_network,
        );
        if config.platform.is_some() || config.browser_version.is_some() {
            context
                .set_identity(
                    config.platform.as_deref(),
                    config.browser_version.as_deref(),
                )
                .map_err(EngineError::InvalidArgument)?;
        }
        if config.accept_insecure_certs {
            context.set_accept_insecure_certs(true);
        }
        if let Some(rules) = &config.host_resolver_rules {
            context.set_host_resolver_rules(rules.clone());
        }
        if config.allow_file_access {
            context.set_allow_file_access(true);
        }
        Ok(Self {
            context: Arc::new(context),
            capture: Arc::new(CaptureState::new(config.capture_network)),
            config,
            dialogs: self.dialogs.clone(),
            emulation: self.emulation.clone(),
            intercept: self.intercept.clone(),
        })
    }

    pub fn new_page(&self) -> Page {
        let id = NEXT_BROWSER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut inner = ObscuraPage::new(format!("rapidon-page-{id}"), self.context.clone());
        inner.set_viewport(self.config.viewport);
        if let Some(screen) = self.config.screen {
            inner.set_screen_size_override(Some(screen), false);
        }
        let emulation = self.emulation.lock().unwrap().clone();
        if let Some(locale) = &emulation.locale {
            inner.set_locale_override(Some(locale.clone()));
        }
        inner.set_media_preferences(emulation.reduced_motion, emulation.dark_color_scheme);
        let dialog_owner = Arc::new(Mutex::new(String::new()));
        {
            let dialogs = self.dialogs.clone();
            let owner = dialog_owner.clone();
            inner.set_dialog_handler(Arc::new(move |request| {
                let label = owner.lock().unwrap().clone();
                dialogs.handle_with_owner(request, &label)
            }));
        }
        // Dialog / window.open interception must be installed before
        // any page script runs, in the top document and every frame.
        inner.set_preload_scripts(vec![preload_script(
            &self.config.unhandled_prompt_behavior,
            &emulation,
        )]);
        if self.capture.enabled {
            let page_id = format!("rapidon-page-{id}");
            let capture = self.capture.clone();
            let owner = page_id.clone();
            inner.on_request(Arc::new(move |info: &RequestInfo| {
                capture.on_request(info, &owner);
            }));
            let capture = self.capture.clone();
            let owner = page_id.clone();
            inner.on_response(Arc::new(
                move |info: &RequestInfo, response: &EngineResponse| {
                    capture.on_response(info, response, &owner);
                },
            ));
            let capture = self.capture.clone();
            inner.on_error(Arc::new(
                move |info: &RequestInfo, error: &str| {
                    capture.on_error(info, error, &page_id);
                },
            ));
            let capture = self.capture.clone();
            inner.on_websocket(Arc::new(move |info: &WebSocketEventInfo| {
                capture.on_websocket(info);
            }));
        }
        let mut page = Page {
            inner,
            dialogs: self.dialogs.clone(),
            capture: self.capture.clone(),
            emulation: self.emulation.clone(),
            intercept: self.intercept.clone(),
            behavior: self.config.unhandled_prompt_behavior.clone(),
            intercept_wired: false,
            clipboard_synced_version: emulation.clipboard_version,
            // Element/shadow ids are seeded per page so they are
            // unique across every window of the process: the same
            // id string is the classic reference and the BiDi
            // sharedId, with no translation table to drift.
            next_element: (id as u64).saturating_mul(1_000_000_000),
            async_counter: 0,
            frame_stack: Vec::new(),
            frame_context_stack: Vec::new(),
            element_frames: HashMap::new(),
            eval_watchdog: None,
            joint_history: Vec::new(),
            joint_index: 0,
            dialog_owner,
            extra_preload_scripts: Vec::new(),
        };
        if self.intercept.lock().unwrap().needs_engine() {
            page.wire_interception();
        }
        page
    }
}

// ---------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------

/// JS helpers injected into every evaluation. Element handles live in
/// `window.__rapidon_elements`; the counter is seeded from Rust so ids
/// never repeat across documents.
const JS_PRELUDE: &str = r#"
function __rapidon_reg(el){
  // A shadow root's reference is its shadow id everywhere
  // (classic shadow reference and BiDi sharedId agree).
  if (el && el.nodeType === 11 && el.host && el.mode)
    return __rapidon_reg_shadow(el);
  var r = window.__rapidon_elements || (window.__rapidon_elements = {});
  // Same element, same reference (W3C known-element identity):
  // find/active-element/script returns of one node must not mint
  // a fresh id each time.
  var ids = window.__rapidon_element_ids ||
    (window.__rapidon_element_ids = new WeakMap());
  var existing = ids.get(el);
  if (existing && r[existing] === el) return existing;
  window.__rapidon_next = (window.__rapidon_next || 0) + 1;
  var id = 'el-' + window.__rapidon_next;
  r[id] = el;
  ids.set(el, id);
  return id;
}
function __rapidon_get(id){
  var r = window.__rapidon_elements || {};
  var el = r[id];
  if (!el || !el.isConnected) {
    var e = new Error('stale element reference: ' + id +
      ' (element is no longer attached to the DOM)');
    e.__rapidon_stale = true;
    throw e;
  }
  return el;
}
function __rapidon_reg_shadow(root){
  var r = window.__rapidon_shadows || (window.__rapidon_shadows = {});
  var ids = window.__rapidon_shadow_ids ||
    (window.__rapidon_shadow_ids = new WeakMap());
  var existing = ids.get(root);
  if (existing && r[existing] === root) return existing;
  window.__rapidon_next = (window.__rapidon_next || 0) + 1;
  var id = 'shadow-' + window.__rapidon_next;
  r[id] = root;
  // Also resolvable as a node reference (BiDi sharedId).
  var elements = window.__rapidon_elements ||
    (window.__rapidon_elements = {});
  elements[id] = root;
  ids.set(root, id);
  return id;
}
function __rapidon_get_shadow(id){
  var r = window.__rapidon_shadows || {};
  var root = r[id];
  if (!root || !root.host || !root.host.isConnected) {
    var e = new Error('stale element reference: shadow root ' + id +
      ' (host is no longer attached to the DOM)');
    e.__rapidon_stale = true;
    throw e;
  }
  return root;
}
function __rapidon_wrap(v, seen, depth){
  if (v === undefined || v === null) return null;
  var t = typeof v;
  if (t === 'number' || t === 'string' || t === 'boolean') return v;
  if (t === 'function' || t === 'symbol' || t === 'bigint') return null;
  if (v && typeof v === 'object') {
    var __cid = -1;
    try {
      if (typeof window.__obscura_contextIdForWindow === 'function') {
        __cid = window.__obscura_contextIdForWindow(v);
      }
    } catch (e) {}
    if (__cid >= 0) return {__rapidon_window_context: __cid};
    if (v._id && window.__rapidon_proxies &&
        window.__rapidon_proxies[v._id] === v) {
      return {__rapidon_window_proxy: v._id};
    }
  }
  if (typeof Element !== 'undefined' && v instanceof Element) {
    var o = {}; o['element-6066-11e4-a52e-4f735466cecf'] = __rapidon_reg(v); return o;
  }
  if (typeof ShadowRoot !== 'undefined' && v instanceof ShadowRoot) {
    var s = {}; s['shadow-6066-11e4-a52e-4f735466cecf'] = __rapidon_reg_shadow(v); return s;
  }
  if (v instanceof Date) return v.toISOString();
  depth = depth || 0;
  if (depth > 10) return null;
  seen = seen || [];
  if (seen.indexOf(v) !== -1) return null;
  seen.push(v);
  var out;
  if (Array.isArray(v)) {
    out = v.map(function(x){ return __rapidon_wrap(x, seen, depth + 1); });
  } else {
    out = {};
    var keys = Object.keys(v);
    for (var i = 0; i < keys.length; i++) {
      var __val;
      try { __val = __rapidon_wrap(v[keys[i]], seen, depth + 1); }
      catch (e) { __val = null; }
      if (keys[i] === '__proto__') {
        Object.defineProperty(out, keys[i], {
          value: __val, enumerable: true, writable: true,
          configurable: true});
      } else {
        out[keys[i]] = __val;
      }
    }
  }
  seen.pop();
  return out;
}
function __rapidon_visible_text(node, hidden){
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
    if (node.shadowRoot) {
      var sout = '';
      var skids = node.shadowRoot.childNodes;
      for (var j = 0; j < skids.length; j++)
        sout += __rapidon_visible_text(skids[j], hidden);
      return sout;
    }
  }
  var out = '';
  var kids = node.childNodes;
  for (var k = 0; k < kids.length; k++)
    out += __rapidon_visible_text(kids[k], hidden);
  return out;
}
function __rapidon_text(el){
  // Rendered text: a display:none / non-rendering element (or
  // one under a display:none ancestor) has none, whatever its
  // textContent; visibility:hidden hides its own text while a
  // descendant may override back to visible. The engine's
  // innerText only excludes hidden descendants, not the root.
  var node = el;
  while (node && node.nodeType === 1) {
    var tag = (node.localName || '').toLowerCase();
    if (node === el &&
        ['script','style','head','title','meta','link','base',
         'template','noscript'].indexOf(tag) !== -1)
      return '';
    try {
      if (getComputedStyle(node).display === 'none') return '';
    } catch (e) {}
    if (node.parentElement) node = node.parentElement;
    else {
      var root = node.getRootNode ? node.getRootNode() : null;
      node = (root && root.host) ? root.host : null;
    }
  }
  var visibility = '';
  try { visibility = getComputedStyle(el).visibility || ''; }
  catch (e) {}
  var t = (visibility === 'hidden' || visibility === 'collapse')
    ? __rapidon_visible_text(el, true)
    : (el.innerText !== undefined && el.innerText !== null)
      ? el.innerText : (el.textContent || '');
  return String(t).replace(/\s+/g, ' ').trim();
}
function __rapidon_displayed(el){
  if (!el.isConnected) return false;
  if (el.tagName === 'INPUT' && el.type === 'hidden') return false;
  if (el.tagName === 'OPTION' || el.tagName === 'OPTGROUP') {
    // Options are popup content with a zero rect in a closed
    // <select>, yet Chrome/Selenium treat them as displayed (and
    // clickable) exactly when their <select> is. An author
    // display:none / visibility:hidden on the option itself, or a
    // hidden select ancestor, still hides it. This keeps
    // is_displayed() and click interactability in agreement.
    var own = getComputedStyle(el);
    if (own.display === 'none' || own.visibility === 'hidden' ||
        own.visibility === 'collapse') return false;
    var select = el.closest ? el.closest('select') : null;
    if (!select) return false;
    return __rapidon_displayed(select);
  }
  // display:none on any ancestor hides the element, but
  // visibility is inherited-and-overridable: a
  // visibility:visible child of a hidden parent IS displayed.
  // Computed style on the element itself already resolves
  // that, so only its own visibility counts.
  var ownStyle = getComputedStyle(el);
  if (ownStyle.visibility === 'hidden' ||
      ownStyle.visibility === 'collapse') return false;
  var node = el;
  while (node && node.nodeType === 1) {
    var s = getComputedStyle(node);
    if (s.display === 'none') return false;
    if (node.parentElement) { node = node.parentElement; }
    else {
      var root = node.getRootNode ? node.getRootNode() : null;
      node = (root && root.host) ? root.host : null;
    }
  }
  var r = el.getBoundingClientRect();
  if (r.width > 0 || r.height > 0) return true;
  // The engine layout gives some inline elements (anchors, spans)
  // a zero box even though they render text. Computed style above
  // already excluded display:none / visibility:hidden, so an
  // inline element with content counts as displayed; a zero-size
  // block still does not.
  var display = getComputedStyle(el).display || '';
  if (display.indexOf('inline') === 0) {
    return (el.textContent && el.textContent.trim().length > 0) ||
           el.children.length > 0;
  }
  return false;
}
function __rapidon_error(kind, message){
  var e = new Error(message);
  e.__rapidon_error = kind;
  return e;
}
// Driver-originated input goes through the engine's own trusted
// input layer (the same __obscura_markTrusted/__obscura_dispatchDomEvent
// pair its CDP Input domain uses), so handlers see isTrusted=true.
// Page-script dispatchEvent stays untrusted: the engine demotes it.
function __rapidon_dispatch(target, event){
  if (typeof window.__obscura_markTrusted === 'function' &&
      typeof window.__obscura_dispatchDomEvent === 'function') {
    try {
      return window.__obscura_dispatchDomEvent(
        target, window.__obscura_markTrusted(event));
    } catch (e) {}
  }
  return target.dispatchEvent(event);
}
function __rapidon_rect(el){
  // W3C rect of a display:none element (or descendant) is zero,
  // whatever synthetic geometry the engine reports (round 5h).
  var node = el;
  while (node && node.nodeType === 1) {
    var s = null;
    try { s = getComputedStyle(node); } catch (e) {}
    if (s && s.display === 'none') {
      return {x:0, y:0, width:0, height:0};
    }
    node = node.parentElement ||
      ((node.getRootNode && node.getRootNode().host) || null);
  }
  var r = el.getBoundingClientRect();
  if (r.width > 0 || r.height > 0) {
    return {x:r.left, y:r.top, width:r.width, height:r.height};
  }
  // The engine layout gives visible inline elements (anchors, spans,
  // labels) no box at all: bounding rect, client rects, Range rects
  // and offsets are all zero even though the text renders. Measuring
  // the same element as inline-block forces a real layout box at its
  // real position; the style attribute is restored synchronously
  // before anything can paint. Only for displayed inline content:
  // a genuinely hidden/empty element keeps its honest zero rect.
  var display = '';
  try { display = getComputedStyle(el).display || ''; } catch (e) {}
  if (display.indexOf('inline') !== 0 || !__rapidon_displayed(el)) {
    return {x:r.left, y:r.top, width:r.width, height:r.height};
  }
  var oldStyle = el.getAttribute ? el.getAttribute('style') : null;
  try {
    el.style.display = 'inline-block';
    var r2 = el.getBoundingClientRect();
    return {x:r2.left, y:r2.top, width:r2.width, height:r2.height};
  } catch (e) {
    return {x:r.left, y:r.top, width:r.width, height:r.height};
  } finally {
    try {
      if (oldStyle === null) el.removeAttribute('style');
      else el.setAttribute('style', oldStyle);
    } catch (e) {}
  }
}
// ---- keyboard -------------------------------------------------------
var __RAPIDON_SPECIAL_KEYS = {
  '\uE000': {key:'Unidentified', code:''},
  '\uE001': {key:'Cancel', code:''},
  '\uE002': {key:'Help', code:'Help'},
  '\uE003': {key:'Backspace', code:'Backspace', keyCode:8},
  '\uE004': {key:'Tab', code:'Tab', keyCode:9},
  '\uE005': {key:'Clear', code:''},
  '\uE006': {key:'Enter', code:'Enter', keyCode:13},
  '\uE007': {key:'Enter', code:'NumpadEnter', keyCode:13, location:1},
  '\uE008': {key:'Shift', code:'ShiftLeft', keyCode:16, location:1, modifier:'shift'},
  '\uE009': {key:'Control', code:'ControlLeft', keyCode:17, location:1, modifier:'control'},
  '\uE00A': {key:'Alt', code:'AltLeft', keyCode:18, location:1, modifier:'alt'},
  '\uE00B': {key:'Pause', code:'Pause'},
  '\uE00C': {key:'Escape', code:'Escape', keyCode:27},
  '\uE00D': {key:' ', code:'Space', keyCode:32, text:' '},
  '\uE00E': {key:'PageUp', code:'PageUp', keyCode:33},
  '\uE00F': {key:'PageDown', code:'PageDown', keyCode:34},
  '\uE010': {key:'End', code:'End', keyCode:35},
  '\uE011': {key:'Home', code:'Home', keyCode:36},
  '\uE012': {key:'ArrowLeft', code:'ArrowLeft', keyCode:37},
  '\uE013': {key:'ArrowUp', code:'ArrowUp', keyCode:38},
  '\uE014': {key:'ArrowRight', code:'ArrowRight', keyCode:39},
  '\uE015': {key:'ArrowDown', code:'ArrowDown', keyCode:40},
  '\uE016': {key:'Insert', code:'Insert', keyCode:45},
  '\uE017': {key:'Delete', code:'Delete', keyCode:46},
  '\uE018': {key:';', code:'', keyCode:186, text:';'},
  '\uE019': {key:'=', code:'NumpadEqual', keyCode:187, location:3, text:'='},
  '\uE024': {key:'*', code:'NumpadMultiply', keyCode:106, location:3, text:'*'},
  '\uE025': {key:'+', code:'NumpadAdd', keyCode:107, location:3, text:'+'},
  '\uE026': {key:',', code:'NumpadComma', keyCode:108, location:3, text:','},
  '\uE027': {key:'-', code:'NumpadSubtract', keyCode:109, location:3, text:'-'},
  '\uE028': {key:'.', code:'NumpadDecimal', keyCode:110, location:3, text:'.'},
  '\uE029': {key:'/', code:'NumpadDivide', keyCode:111, location:3, text:'/'},
  '\uE03D': {key:'Meta', code:'MetaLeft', keyCode:91, location:1, modifier:'meta'},
  '\uE040': {key:'ZenkakuHankaku', code:'', keyCode:0},
  '\uE050': {key:'Shift', code:'ShiftRight', keyCode:16, location:2, modifier:'shift'},
  '\uE051': {key:'Control', code:'ControlRight', keyCode:17, location:2, modifier:'control'},
  '\uE052': {key:'Alt', code:'AltRight', keyCode:18, location:2, modifier:'alt'},
  '\uE053': {key:'Meta', code:'MetaRight', keyCode:91, location:2, modifier:'meta'},
  '\uE054': {key:'PageUp', code:'Numpad9', keyCode:33, location:3},
  '\uE055': {key:'PageDown', code:'Numpad3', keyCode:34, location:3},
  '\uE056': {key:'End', code:'Numpad1', keyCode:35, location:3},
  '\uE057': {key:'Home', code:'Numpad7', keyCode:36, location:3},
  '\uE058': {key:'ArrowLeft', code:'Numpad4', keyCode:37, location:3},
  '\uE059': {key:'ArrowUp', code:'Numpad8', keyCode:38, location:3},
  '\uE05A': {key:'ArrowRight', code:'Numpad6', keyCode:39, location:3},
  '\uE05B': {key:'ArrowDown', code:'Numpad2', keyCode:40, location:3},
  '\uE05C': {key:'Insert', code:'Numpad0', keyCode:45, location:3},
  '\uE05D': {key:'Delete', code:'NumpadDecimal', keyCode:46, location:3}
};
for (var __fi = 0; __fi < 12; __fi++) {
  __RAPIDON_SPECIAL_KEYS[String.fromCharCode(0xE031 + __fi)] =
    {key:'F' + (__fi + 1), code:'F' + (__fi + 1), keyCode:112 + __fi};
}
for (var __ni = 0; __ni < 10; __ni++) {
  __RAPIDON_SPECIAL_KEYS[String.fromCharCode(0xE01A + __ni)] =
    {key:String(__ni), code:'Numpad' + __ni, keyCode:96 + __ni, location:3, text:String(__ni)};
}
function __rapidon_key_info(value, shift){
  var special = __RAPIDON_SPECIAL_KEYS[value];
  if (special) return special;
  if (value === '\n' || value === '\r') return __RAPIDON_SPECIAL_KEYS['\uE007'];
  if (value === '\t') return __RAPIDON_SPECIAL_KEYS['\uE004'];
  var ch = value;
  var key = ch;
  if (shift && ch.length === 1 && ch >= 'a' && ch <= 'z') key = ch.toUpperCase();
  var code = '';
  if (/^[a-zA-Z]$/.test(ch)) code = 'Key' + ch.toUpperCase();
  else if (/^[0-9]$/.test(ch)) code = 'Digit' + ch;
  else if (ch === ' ') code = 'Space';
  else if (ch === '-') code = 'Minus';
  else if (ch === '=') code = 'Equal';
  else if (ch === '.') code = 'Period';
  else if (ch === ',') code = 'Comma';
  else if (ch === '/') code = 'Slash';
  else if (ch === ';') code = 'Semicolon';
  else if (ch === "'") code = 'Quote';
  else if (ch === '"' || ch === "'") code = 'Quote';
  else if (ch === '[' || ch === '{') code = 'BracketLeft';
  else if (ch === ']' || ch === '}') code = 'BracketRight';
  else if (ch === '\\' || ch === '|') code = 'Backslash';
  else if (ch === '`' || ch === '~') code = 'Backquote';
  else if ('!@#$%^&*()'.indexOf(ch) !== -1) {
    code = 'Digit' + String(('!@#$%^&*()'.indexOf(ch) + 1) % 10);
  }
  else if (ch === '_' ) code = 'Minus';
  else if (ch === '+') code = 'Equal';
  else if (ch === '<') code = 'Comma';
  else if (ch === '>') code = 'Period';
  else if (ch === '?') code = 'Slash';
  else if (ch === ':') code = 'Semicolon';
  var keyCode = key.length === 1 && key.charCodeAt(0) < 128
    ? key.toUpperCase().charCodeAt(0) : 0;
  return {key:key, code:code, keyCode:keyCode, text:key};
}
function __rapidon_input_state(){
  if (!window.__rapidon_input) {
    window.__rapidon_input = {
      pointers: {}, nextPointerId: 1,
      modifiers: {shift:false, control:false, alt:false, meta:false},
      pressedKeys: {}, lastClick: null, dnd: null, spaceTarget: null
    };
  }
  return window.__rapidon_input;
}
function __rapidon_modifier_init(state){
  return {
    shiftKey: !!state.modifiers.shift,
    ctrlKey: !!state.modifiers.control,
    altKey: !!state.modifiers.alt,
    metaKey: !!state.modifiers.meta
  };
}
function __rapidon_dispatch_key(target, type, info, state){
  var init = __rapidon_modifier_init(state);
  init.bubbles = true; init.cancelable = true; init.composed = true;
  init.key = info.key; init.code = info.code || '';
  init.keyCode = info.keyCode || 0; init.which = info.keyCode || 0;
  init.location = info.location || 0; init.repeat = false;
  var event;
  try { event = new KeyboardEvent(type, init); }
  catch (e) { event = new Event(type, init); }
  try {
    Object.defineProperty(event, 'keyCode', {value: info.keyCode || 0});
    Object.defineProperty(event, 'which', {value: info.keyCode || 0});
  } catch (e) {}
  return __rapidon_dispatch(target, event);
}
function __rapidon_is_editable(el){
  if (!el || el.disabled || el.readOnly) return false;
  if (el.isContentEditable) return true;
  if (el.tagName === 'TEXTAREA') return true;
  if (el.tagName === 'INPUT') {
    return ['text','search','url','tel','password','email','number','date',
            'month','week','time','datetime-local',''].indexOf(
              (el.type || 'text').toLowerCase()) !== -1;
  }
  return false;
}
function __rapidon_fire_input(el, data, inputType){
  try {
    __rapidon_dispatch(el, new InputEvent('input',
      {bubbles:true, composed:true, data:data, inputType:inputType}));
  } catch (e) {
    __rapidon_dispatch(el, new Event('input', {bubbles:true, composed:true}));
  }
}
function __rapidon_before_input(el, data, inputType){
  try {
    return __rapidon_dispatch(el, new InputEvent('beforeinput',
      {bubbles:true, composed:true, cancelable:true, data:data,
       inputType:inputType}));
  } catch (e) { return true; }
}
function __rapidon_set_value(el, next){
  // Real keystrokes mutate the value through the browser's
  // internal setter, bypassing any own-property 'value' setter a
  // framework installed (React's value tracker). Writing
  // el.value directly updates React's tracked value first, so
  // its input-event handler dedupes and onChange never fires.
  // The prototype descriptor is the native setter a real edit
  // effectively uses; fall back to plain assignment when the
  // prototype has none.
  try {
    var proto = el.tagName === 'TEXTAREA'
      ? window.HTMLTextAreaElement.prototype
      : window.HTMLInputElement.prototype;
    var desc = Object.getOwnPropertyDescriptor(proto, 'value');
    if (desc && desc.set) { desc.set.call(el, next); return; }
  } catch (e) {}
  el.value = next;
}
function __rapidon_insert_text(el, text){
  if (!__rapidon_is_editable(el) || !text) return false;
  if (!__rapidon_before_input(el, text, 'insertText')) return false;
  if (el.isContentEditable) {
    var sel = window.getSelection ? window.getSelection() : null;
    var done = false;
    if (sel && sel.rangeCount > 0) {
      var range = sel.getRangeAt(0);
      if (el.contains(range.commonAncestorContainer)) {
        range.deleteContents();
        var node = document.createTextNode(text);
        range.insertNode(node);
        range.setStartAfter(node); range.collapse(true);
        sel.removeAllRanges(); sel.addRange(range);
        done = true;
      }
    }
    if (!done) el.textContent += text;
  } else {
    var value = String(el.value);
    var start = el.selectionStart, end = el.selectionEnd;
    if (start === null || start === undefined) { start = end = value.length; }
    var next = value.slice(0, start) + text + value.slice(end);
    var max = el.maxLength;
    if (max && max > 0 && next.length > max) {
      next = next.slice(0, max);
    }
    __rapidon_set_value(el, next);
    var caret = Math.min(start + text.length, next.length);
    try { el.setSelectionRange(caret, caret); } catch (e) {}
  }
  __rapidon_fire_input(el, text, 'insertText');
  return true;
}
function __rapidon_delete_text(el, forward){
  if (!__rapidon_is_editable(el)) return false;
  var inputType = forward ? 'deleteContentForward' : 'deleteContentBackward';
  if (!__rapidon_before_input(el, null, inputType)) return false;
  if (el.isContentEditable) {
    var sel = window.getSelection ? window.getSelection() : null;
    if (sel && sel.rangeCount > 0) {
      var range = sel.getRangeAt(0);
      if (range.collapsed) {
        if (forward) sel.modify('extend', 'forward', 'character');
        else sel.modify('extend', 'backward', 'character');
        range = sel.getRangeAt(0);
      }
      range.deleteContents();
    }
  } else {
    var value = String(el.value);
    var start = el.selectionStart, end = el.selectionEnd;
    if (start === null || start === undefined) {
      if (!forward && value.length > 0) {
        __rapidon_set_value(el, value.slice(0, -1));
      } else return false;
    } else {
      if (start === end) {
        if (forward) end = Math.min(value.length, end + 1);
        else start = Math.max(0, start - 1);
      }
      if (start === end) return false;
      __rapidon_set_value(el, value.slice(0, start) + value.slice(end));
      try { el.setSelectionRange(start, start); } catch (e) {}
    }
  }
  __rapidon_fire_input(el, null, inputType);
  return true;
}
function __rapidon_focus_next(reverse){
  var selector = 'a[href], button, input, select, textarea, ' +
    '[tabindex], [contenteditable]';
  var nodes = Array.prototype.slice.call(document.querySelectorAll(selector))
    .filter(function(el) {
      if (el.disabled) return false;
      if (el.tagName === 'INPUT' && el.type === 'hidden') return false;
      var tab = el.getAttribute('tabindex');
      if (tab !== null && parseInt(tab, 10) < 0) return false;
      return __rapidon_displayed(el);
    });
  if (nodes.length === 0) return false;
  var index = nodes.indexOf(document.activeElement);
  var next;
  if (index === -1) next = reverse ? nodes[nodes.length - 1] : nodes[0];
  else next = nodes[(index + (reverse ? -1 : 1) + nodes.length) % nodes.length];
  next.focus();
  return true;
}
function __rapidon_activate(el){
  // Fire the engine's native activation (checkbox toggle, link
  // navigation, form submit, label forwarding) without re-firing
  // click handlers: the synthetic click was already dispatched.
  if (el.tagName === 'OPTION') {
    // The engine's native option.click() only fires the click
    // event; it does not change the selection. A driver click on
    // an <option> (Selenium's Select) selects it in a single
    // select, toggles it in a multiple select, and fires
    // input/change on the <select> when the selection changed.
    // A click handler that called preventDefault() never reaches
    // here, matching native activation behaviour.
    var select = el.closest ? el.closest('select') : null;
    if (!select || el.disabled || select.disabled) return;
    var next = select.multiple ? !el.selected : true;
    if (el.selected === next) return;
    el.selected = next;
    __rapidon_dispatch(select, new Event('input', {bubbles:true}));
    __rapidon_dispatch(select, new Event('change', {bubbles:true}));
    return;
  }
  var anyAnchor = el.closest ? el.closest('a[href]') : null;
  if (anyAnchor && /^javascript:/i.test(anyAnchor.href)) {
    // A javascript: link runs its script in the page when
    // activated (e.g. javascript:window.close()); the
    // engine's native click does not evaluate it.
    var code = anyAnchor.href.slice('javascript:'.length);
    try { code = decodeURIComponent(code); } catch (e) {}
    try { (0, eval)(code); } catch (e) {}
    return;
  }
  var anchor = el.closest ? el.closest('a[target]') : null;
  if (anchor && anchor.href) {
    var targetName = String(anchor.getAttribute('target'));
    var lower = targetName.toLowerCase();
    if (lower === '_self' || lower === '_top' ||
        lower === '_parent') {
      // The engine's native anchor activation does not
      // navigate at all when a target attribute is present
      // inside a frame. Navigate the named browsing context
      // explicitly: _self is this frame, _parent/_top go
      // through the parent/top window, falling back to the
      // driver queue (which navigates the top-level context)
      // when the cross-realm location assignment is refused.
      if (lower === '_self' || window === window.top) {
        window.location.href = anchor.href;
      } else {
        var dest = lower === '_top' ? window.top : window.parent;
        var navigated = false;
        try {
          dest.location.href = anchor.href;
          navigated = true;
        } catch (e) {}
        if (!navigated) {
          window.__rapidon_proxy_actions =
            window.__rapidon_proxy_actions || [];
          window.__rapidon_proxy_actions.push(
            {id: '__self__', action: 'navigate', url: anchor.href});
        }
      }
      return;
    }
    if (lower !== '_self' && lower !== '_top' && lower !== '_parent') {
      var queuedTarget = lower === '_blank' ? '_blank' : targetName;
      // The trusted click already passed the preload anchor
      // listener, which queued this open; queueing again would
      // create a duplicate window. Only queue when the click did
      // not reach that listener (page stopPropagation).
      var last = window.__rapidon_last_queued_open;
      var alreadyQueued = last && last.url === anchor.href &&
        last.target === queuedTarget && Date.now() - last.time < 2000;
      if (!alreadyQueued) {
        if (typeof window.__rapidon_queue_open === 'function') {
          window.__rapidon_queue_open(anchor.href, queuedTarget);
        } else {
          window.__rapidon_window_opens = window.__rapidon_window_opens || [];
          window.__rapidon_window_opens.push(
            {url: anchor.href, target: targetName});
        }
      }
      return;
    }
  }
  // Run native activation with page click handlers suppressed by
  // the preload capture guard (see __rapidon_suppress_activation).
  window.__rapidon_suppress_activation = true;
  try { el.click(); } catch (e) {}
  window.__rapidon_suppress_activation = false;
  // Label forwarding: the forwarded click on the labelled control
  // was suppressed with the label's; deliver it as a trusted click
  // so control handlers observe it exactly once. (Trusted dispatch
  // does not itself toggle in this engine, so no double toggle.)
  if (el.tagName === 'LABEL' && el.control && el.control !== el) {
    __rapidon_dispatch(el.control, new MouseEvent('click',
      {bubbles: true, cancelable: true, composed: true, button: 0}));
  }
}
function __rapidon_selected_text(target){
  if (target && (target.tagName === 'INPUT' ||
                 target.tagName === 'TEXTAREA') &&
      target.selectionStart !== null &&
      target.selectionStart !== undefined &&
      target.selectionEnd !== null &&
      target.selectionEnd !== undefined) {
    return String(target.value).slice(
      target.selectionStart, target.selectionEnd);
  }
  var sel = window.getSelection ? window.getSelection() : null;
  return sel ? String(sel.toString()) : '';
}
function __rapidon_copy_selection(target){
  var text = __rapidon_selected_text(target);
  if (!text) return;
  var store = {};
  var clipboardData = {
    setData: function(type, value) { store[type] = String(value); },
    getData: function(type) { return store[type] || ''; },
    clearData: function(type) {
      if (type) delete store[type]; else store = {};
    },
    types: []
  };
  var event;
  try {
    event = new ClipboardEvent('copy',
      {bubbles:true, cancelable:true, composed:true});
  } catch (e) {
    event = new Event('copy',
      {bubbles:true, cancelable:true, composed:true});
  }
  try {
    Object.defineProperty(event, 'clipboardData',
      {value: clipboardData});
  } catch (e) {}
  var allowed = __rapidon_dispatch(target, event);
  // A handler that preventDefault()s and sets its own data wins;
  // otherwise the selection itself lands on the clipboard, where
  // navigator.clipboard.readText() and the session clipboard
  // endpoint observe it.
  var copied = store['text/plain'] !== undefined
    ? store['text/plain'] : (allowed ? text : null);
  if (copied === null) return;
  window.__rapidon_clipboard_text = copied;
  window.__rapidon_clipboard_out = copied;
}
function __rapidon_key_down(info, state){
  var target = document.activeElement || document.body || document.documentElement;
  if (info.modifier) state.modifiers[info.modifier] = true;
  state.pressedKeys[info.key] = info;
  var allowed = __rapidon_dispatch_key(target, 'keydown', info, state);
  if (!allowed) return;
  // keypress follows keydown for printable keys and Enter, with
  // charCode/which set to the character (legacy UI events).
  if ((info.text || info.key === 'Enter') &&
      !state.modifiers.control && !state.modifiers.meta &&
      !state.modifiers.alt) {
    var pressInfo = {
      key: info.key, code: info.code, location: info.location,
      keyCode: info.key === 'Enter' ? 13 : info.text.charCodeAt(0)
    };
    if (!__rapidon_dispatch_key(target, 'keypress', pressInfo, state)) {
      return;
    }
  }
  var mods = state.modifiers;
  if (info.text && !mods.control && !mods.meta && !mods.alt) {
    if (info.key === ' ' && target && (target.tagName === 'BUTTON' ||
        (target.tagName === 'INPUT' &&
         ['checkbox','radio','button','submit','reset'].indexOf(target.type) !== -1) ||
        target.getAttribute && target.getAttribute('role') === 'button')) {
      state.spaceTarget = target;
      return;
    }
    __rapidon_insert_text(target, info.text);
    return;
  }
  if ((mods.control || mods.meta) &&
      (info.key === 'a' || info.key === 'A')) {
    if (__rapidon_is_editable(target) && target.select) {
      target.select();
    } else if (target && target.isContentEditable &&
               window.getSelection && document.createRange) {
      var range = document.createRange();
      range.selectNodeContents(target);
      var sel = window.getSelection();
      sel.removeAllRanges();
      sel.addRange(range);
    }
    return;
  }
  if ((mods.control || mods.meta) &&
      (info.key === 'c' || info.key === 'C')) {
    __rapidon_copy_selection(target);
    return;
  }
  if ((mods.control || mods.meta) &&
      (info.key === 'x' || info.key === 'X')) {
    // Cut = copy + delete the selection (no-op without a selection,
    // matching Chrome: __rapidon_copy_selection leaves the clipboard
    // untouched when nothing is selected).
    if (__rapidon_selected_text(target)) {
      __rapidon_copy_selection(target);
      __rapidon_delete_text(target, false);
    }
    return;
  }
  if ((mods.control || mods.meta) &&
      (info.key === 'v' || info.key === 'V')) {
    // Paste from the session clipboard (the same store Ctrl+C and
    // navigator.clipboard write): a cancelable paste event first —
    // a handler that preventDefault()s owns the insertion — then
    // insert at the caret, replacing any selection.
    var pasteText = window.__rapidon_clipboard_text || '';
    var pasteData = {
      getData: function(type) {
        return type === 'text/plain' || type === 'text' ? pasteText : '';
      },
      setData: function() {}, clearData: function() {},
      types: pasteText ? ['text/plain'] : []
    };
    var pasteEvent;
    try {
      pasteEvent = new ClipboardEvent('paste',
        {bubbles:true, cancelable:true, composed:true});
    } catch (e) {
      pasteEvent = new Event('paste',
        {bubbles:true, cancelable:true, composed:true});
    }
    try {
      Object.defineProperty(pasteEvent, 'clipboardData',
        {value: pasteData});
    } catch (e) {}
    if (__rapidon_dispatch(target, pasteEvent) && pasteText) {
      __rapidon_insert_text(target, pasteText);
    }
    return;
  }
  switch (info.key) {
    case 'Enter':
      if (target && target.tagName === 'TEXTAREA') {
        __rapidon_insert_text(target, '\n');
      } else if (target && target.isContentEditable) {
        __rapidon_insert_text(target, '\n');
      } else if (target && target.tagName === 'INPUT' && target.form) {
        target.dispatchEvent(new Event('change', {bubbles:true}));
        if (target.form.requestSubmit) target.form.requestSubmit();
        else target.form.submit();
      } else if (target && (target.tagName === 'BUTTON' ||
                 target.tagName === 'A' ||
                 (target.tagName === 'INPUT' &&
                  ['submit','button','checkbox','radio'].indexOf(target.type) !== -1))) {
        if (__rapidon_dispatch(target, new PointerEvent('click',
              {bubbles:true, cancelable:true, composed:true, button:0}))) {
          __rapidon_activate(target);
        }
      }
      break;
    case 'Backspace': __rapidon_delete_text(target, false); break;
    case 'Delete': __rapidon_delete_text(target, true); break;
    case 'Tab': __rapidon_focus_next(!!mods.shift); break;
    case 'ArrowLeft': case 'ArrowRight': case 'Home': case 'End':
      if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA')
          && target.selectionStart !== null && target.selectionStart !== undefined) {
        var pos = target.selectionStart;
        var len = String(target.value).length;
        // With a non-collapsed selection and no Shift, an arrow
        // collapses to the selection edge instead of moving
        // one character from its start.
        var collapsed = target.selectionStart === target.selectionEnd;
        if (info.key === 'ArrowLeft') {
          pos = !collapsed && !mods.shift
            ? target.selectionStart : Math.max(0, pos - 1);
        }
        if (info.key === 'ArrowRight') {
          pos = !collapsed && !mods.shift
            ? target.selectionEnd : Math.min(len, pos + 1);
        }
        if (info.key === 'Home') pos = 0;
        if (info.key === 'End') pos = len;
        try {
          if (mods.shift && (info.key === 'ArrowLeft' ||
                             info.key === 'ArrowRight')) {
            var end = info.key === 'ArrowRight'
              ? Math.min(len, target.selectionEnd + 1)
              : Math.max(target.selectionStart, target.selectionEnd - 1);
            target.setSelectionRange(target.selectionStart, end);
          } else {
            target.setSelectionRange(pos,
              mods.shift ? target.selectionEnd : pos);
          }
        } catch (e) {}
      } else if (info.key === 'Home') window.scrollTo(window.scrollX, 0);
      else if (info.key === 'End') {
        window.scrollTo(window.scrollX, document.documentElement.scrollHeight);
      }
      break;
    case 'PageDown': window.scrollBy(0, window.innerHeight * 0.9); break;
    case 'PageUp': window.scrollBy(0, -window.innerHeight * 0.9); break;
    case 'ArrowDown': if (!__rapidon_is_editable(target)) window.scrollBy(0, 40); break;
    case 'ArrowUp': if (!__rapidon_is_editable(target)) window.scrollBy(0, -40); break;
  }
}
function __rapidon_key_up(info, state){
  var target = document.activeElement || document.body || document.documentElement;
  if (info.modifier) state.modifiers[info.modifier] = false;
  delete state.pressedKeys[info.key];
  __rapidon_dispatch_key(target, 'keyup', info, state);
  if (info.key === ' ' && state.spaceTarget && state.spaceTarget === target) {
    state.spaceTarget = null;
    if (__rapidon_dispatch(target, new PointerEvent('click',
          {bubbles:true, cancelable:true, composed:true, button:0}))) {
      __rapidon_activate(target);
    }
  }
}
function __rapidon_type(el, text){
  if (el.disabled) {
    throw __rapidon_error('not interactable', 'element is disabled');
  }
  // An element that already has focus keeps its caret/selection:
  // send_keys after Ctrl+A (or a script/click-placed selection)
  // must replace the selection, not append past it. Only a
  // freshly focused element starts typing at the end (append).
  var wasFocused = document.activeElement === el;
  if (el.focus) el.focus();
  var state = {
    modifiers: {shift:false, control:false, alt:false, meta:false},
    pressedKeys: {}, spaceTarget: null
  };
  if (el.tagName === 'SELECT') {
    var typed = '';
    for (var i = 0; i < text.length; i++) {
      var ch = text[i];
      if (__RAPIDON_SPECIAL_KEYS[ch]) continue;
      typed += ch;
      var options = el.options || [];
      for (var j = 0; j < options.length; j++) {
        if (String(options[j].text).toLowerCase().indexOf(typed.toLowerCase()) === 0) {
          el.selectedIndex = j;
          __rapidon_dispatch(el, new Event('input', {bubbles:true}));
          __rapidon_dispatch(el, new Event('change', {bubbles:true}));
          break;
        }
      }
    }
    return;
  }
  if (!wasFocused &&
      (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') &&
      el.selectionStart !== null && el.selectionStart !== undefined) {
    var len = String(el.value).length;
    try { el.setSelectionRange(len, len); } catch (e) {}
  }
  if (!wasFocused && el.isContentEditable) {
    // Send-keys to a freshly focused contenteditable starts
    // after its last text node (append), unlike a script
    // focus() which leaves the caret at the start.
    try {
      var sel = window.getSelection();
      var range = document.createRange();
      range.selectNodeContents(el);
      range.collapse(false);
      sel.removeAllRanges();
      sel.addRange(range);
    } catch (e) {}
  }
  var held = [];
  var chars = Array.from(text);
  for (var k = 0; k < chars.length; k++) {
    var info = __rapidon_key_info(chars[k], state.modifiers.shift);
    if (info.modifier) {
      if (state.modifiers[info.modifier]) {
        __rapidon_key_up(info, state);
        held = held.filter(function(h) { return h !== info; });
      } else {
        __rapidon_key_down(info, state);
        held.push(info);
      }
      continue;
    }
    __rapidon_key_down(info, state);
    __rapidon_key_up(info, state);
  }
  for (var m = held.length - 1; m >= 0; m--) __rapidon_key_up(held[m], state);
}
// ---- pointer / wheel / drag ----------------------------------------
function __rapidon_chain(el){
  var out = [];
  var node = el;
  while (node && node.nodeType === 1) {
    out.push(node);
    if (node.parentElement) node = node.parentElement;
    else {
      var root = node.getRootNode ? node.getRootNode() : null;
      node = (root && root.host) ? root.host : null;
    }
  }
  return out;
}
// W3C in-view centre point: centre of the part of the element
// clipped by the viewport and by overflow-clipping ancestors,
// floored to a CSS pixel. An element with no visible part is
// scrolled into view first; a partially visible element is NOT
// scrolled (its visible centre is clicked where it lies).
function __rapidon_clipped_center(el){
  var r = __rapidon_rect(el);
  var left = Math.max(r.x, 0), top = Math.max(r.y, 0);
  var right = Math.min(r.x + r.width, window.innerWidth);
  var bottom = Math.min(r.y + r.height, window.innerHeight);
  var anc = el.parentElement;
  while (anc) {
    var cs = null;
    try { cs = getComputedStyle(anc); } catch (e) {}
    if (cs && (cs.overflow === 'hidden' || cs.overflow === 'scroll' ||
               cs.overflow === 'auto' || cs.overflowX === 'hidden' ||
               cs.overflowX === 'scroll' || cs.overflowX === 'auto' ||
               cs.overflowY === 'hidden' || cs.overflowY === 'scroll' ||
               cs.overflowY === 'auto')) {
      var ar = anc.getBoundingClientRect();
      left = Math.max(left, ar.left); top = Math.max(top, ar.top);
      right = Math.min(right, ar.right);
      bottom = Math.min(bottom, ar.bottom);
    }
    anc = anc.parentElement ||
      ((anc.getRootNode && anc.getRootNode().host) || null);
  }
  if (right <= left || bottom <= top) return null;
  return {x: Math.floor((left + right) / 2),
          y: Math.floor((top + bottom) / 2)};
}
function __rapidon_inview_center(el){
  function clipped() { return __rapidon_clipped_center(el); }
  var point = clipped();
  if (point) return point;
  var rect = __rapidon_rect(el);
  if (rect.x < window.innerWidth && rect.y < window.innerHeight &&
      rect.x + rect.width > 0 && rect.y + rect.height > 0) {
    // In the viewport but clipped away by an overflow:hidden
    // ancestor: not interactable, and scrolling must not
    // resurrect it.
    return null;
  }
  if (el.scrollIntoView) {
    try { el.scrollIntoView({block:'center', inline:'center'}); }
    catch (e) {}
  }
  return clipped();
}
function __rapidon_hit(x, y){
  var el = null;
  try { el = document.elementFromPoint(x, y); } catch (e) {}
  if (el && el !== document.documentElement && el !== document.body) {
    // Descend into shadow trees: a real hit test lands on the
    // innermost element (events retarget on the way out), so
    // clicking a host whose shadow checkbox covers the point
    // toggles the checkbox.
    var node = el;
    for (var depth = 0; depth < 16; depth++) {
      var root = null;
      try {
        root = node.shadowRoot ||
          (window.__obscura_shadowRootForHost
            ? window.__obscura_shadowRootForHost(node) : null);
      } catch (e) {}
      if (!root || !root.elementFromPoint) break;
      var inner = null;
      try { inner = root.elementFromPoint(x, y); } catch (e) {}
      if (!inner || inner === node) break;
      node = inner;
    }
    return node;
  }
  // The engine layout gives visible inline elements (anchors,
  // spans, labels) no box, so elementFromPoint misses them even
  // though they render at a real position (__rapidon_rect
  // measures it). A real hit test would land on the smallest
  // interactive element whose measured rect contains the point.
  // Shadow trees are searched too (open and, driver-privileged,
  // closed): without layout a shadow child's rect is unrelated
  // to its host's, so elementFromPoint lands on <body> and a
  // click on the child returned 200 without firing its handler.
  try {
    var selector = 'a[href], button, input, select, textarea, ' +
      'label, [tabindex], [contenteditable]';
    var candidates = [];
    var collect = function(scope, depth) {
      if (!scope || depth > 16) return;
      var found = scope.querySelectorAll(selector);
      for (var i = 0; i < found.length; i++) candidates.push(found[i]);
      var all = scope.querySelectorAll('*');
      for (var j = 0; j < all.length; j++) {
        var root = null;
        try {
          root = all[j].shadowRoot ||
            (window.__obscura_shadowRootForHost
              ? window.__obscura_shadowRootForHost(all[j]) : null);
        } catch (e) {}
        if (root) collect(root, depth + 1);
      }
    };
    collect(document, 0);
    var best = null;
    var bestArea = Infinity;
    for (var i = 0; i < candidates.length; i++) {
      var node = candidates[i];
      if (!__rapidon_displayed(node)) continue;
      var r = __rapidon_rect(node);
      if (r.width > 0 && r.height > 0 &&
          x >= r.x && x < r.x + r.width &&
          y >= r.y && y < r.y + r.height &&
          r.width * r.height < bestArea) {
        best = node;
        bestArea = r.width * r.height;
      }
    }
    if (best) return best;
  } catch (e) {}
  return el || document.documentElement;
}
function __rapidon_button_mask(button){
  return [1, 4, 2, 8, 16][button] || 1;
}
function __rapidon_mouse_dispatch(target, type, src, button, detail, related){
  var state = __rapidon_input_state();
  var init = __rapidon_modifier_init(state);
  init.bubbles = !(type === 'mouseenter' || type === 'mouseleave' ||
                   type === 'pointerenter' || type === 'pointerleave');
  init.cancelable = true;
  init.composed = true;
  init.view = window;
  init.clientX = src.x; init.clientY = src.y;
  init.screenX = src.x; init.screenY = src.y;
  init.button = (type.indexOf('pointer') !== 0 && button < 0)
    ? 0 : button;
  init.buttons = src.buttons;
  init.detail = detail || 0;
  if (related) init.relatedTarget = related;
  var event;
  if (type.indexOf('pointer') === 0) {
    init.pointerId = src.pointerId;
    init.pointerType = src.pointerType || 'mouse';
    init.isPrimary = !!src.isPrimary;
    var props = src.props || {};
    init.width = props.width !== undefined ? props.width : 1;
    init.height = props.height !== undefined ? props.height : 1;
    init.pressure = props.pressure !== undefined
      ? props.pressure : (src.buttons ? 0.5 : 0);
    if (props.tangentialPressure !== undefined)
      init.tangentialPressure = props.tangentialPressure;
    if (props.tiltX !== undefined) init.tiltX = props.tiltX;
    if (props.tiltY !== undefined) init.tiltY = props.tiltY;
    if (props.twist !== undefined) init.twist = props.twist;
    if (props.altitudeAngle !== undefined)
      init.altitudeAngle = props.altitudeAngle;
    if (props.azimuthAngle !== undefined)
      init.azimuthAngle = props.azimuthAngle;
    try { event = new PointerEvent(type, init); }
    catch (e) { event = new MouseEvent(type, init); }
  } else {
    event = new MouseEvent(type, init);
  }
  return __rapidon_dispatch(target, event);
}
function __rapidon_data_transfer(){
  var store = {};
  return {
    dropEffect: 'none', effectAllowed: 'all',
    files: [], items: [], types: [],
    setData: function(type, value) {
      store[type] = String(value);
      if (this.types.indexOf(type) === -1) this.types.push(type);
    },
    getData: function(type) { return store[type] || ''; },
    clearData: function(type) {
      if (type) delete store[type]; else store = {};
    },
    setDragImage: function() {}
  };
}
function __rapidon_drag_dispatch(target, type, src, dt){
  var event = new Event(type, {bubbles:true, cancelable:true, composed:true});
  try { Object.defineProperty(event, 'dataTransfer', {value: dt}); } catch (e) {}
  try {
    Object.defineProperty(event, 'clientX', {value: src.x});
    Object.defineProperty(event, 'clientY', {value: src.y});
  } catch (e) {}
  return __rapidon_dispatch(target, event);
}
function __rapidon_pointer_move(src, x, y){
  var state = __rapidon_input_state();
  if (x < 0 || y < 0 || x > window.innerWidth || y > window.innerHeight) {
    throw __rapidon_error('move target out of bounds',
      'pointer move to (' + x + ',' + y + ') is outside the viewport ' +
      window.innerWidth + 'x' + window.innerHeight);
  }
  var target = __rapidon_hit(x, y);
  // The pointer starts at the viewport origin: a first move to
  // (0,0) is not a move at all and fires no events.
  if (!src.target && !src.moved && x === 0 && y === 0) {
    src.target = target;
    return;
  }
  src.moved = true;
  if (!src.hoverLost && src.target && src.target === target &&
      src.x === x && src.y === y) {
    return;
  }
  src.x = x; src.y = y;
  // A pen loses hover while it is down (it leaves proximity
  // range): the next move re-enters, firing pointerover/enter
  // again even over the same element.
  var previous = src.hoverLost ? null : src.target;
  src.hoverLost = false;
  if (previous !== target) {
    var oldChain = previous ? __rapidon_chain(previous) : [];
    var newChain = __rapidon_chain(target);
    if (previous && previous.isConnected) {
      __rapidon_mouse_dispatch(previous, 'pointerout', src, -1, 0, target);
      __rapidon_mouse_dispatch(previous, 'mouseout', src, -1, 0, target);
      oldChain.forEach(function(node) {
        if (newChain.indexOf(node) === -1) {
          __rapidon_mouse_dispatch(node, 'pointerleave', src, -1, 0, target);
          __rapidon_mouse_dispatch(node, 'mouseleave', src, -1, 0, target);
        }
      });
    }
    __rapidon_mouse_dispatch(target, 'pointerover', src, -1, 0, previous);
    __rapidon_mouse_dispatch(target, 'mouseover', src, -1, 0, previous);
    newChain.slice().reverse().forEach(function(node) {
      if (oldChain.indexOf(node) === -1) {
        __rapidon_mouse_dispatch(node, 'pointerenter', src, -1, 0, previous);
        __rapidon_mouse_dispatch(node, 'mouseenter', src, -1, 0, previous);
      }
    });
    src.target = target;
  }
  __rapidon_mouse_dispatch(target, 'pointermove', src, -1, 0, null);
  __rapidon_mouse_dispatch(target, 'mousemove', src, -1, 0, null);
  // HTML5 drag-and-drop once the pointer moves with the primary
  // button held on a draggable element.
  if ((src.buttons & 1) && src.downTarget && !state.dnd) {
    var draggable = src.downTarget.closest
      ? src.downTarget.closest('[draggable="true"]') : null;
    if (draggable && Math.hypot(x - src.downX, y - src.downY) > 4) {
      var dt = __rapidon_data_transfer();
      if (__rapidon_drag_dispatch(draggable, 'dragstart', src, dt)) {
        // The current target starts as the source element: the
        // first drag update fires dragover there, not dragenter
        // (Chrome behaviour the WPT drag test pins:
        // mousemove, dragstart, dragover, ...).
        state.dnd = {source: draggable, dt: dt, target: draggable,
                     dropAllowed: false};
      } else {
        src.downTarget = null;
      }
    }
  }
  if (state.dnd) {
    var dnd = state.dnd;
    __rapidon_drag_dispatch(dnd.source, 'drag', src, dnd.dt);
    // HTML drag-and-drop processing model: when the immediate
    // user selection is the body element, the current target
    // element is left unchanged (a release on the exact corner
    // of the drop target hit-tests as body, yet the drop still
    // lands on the target whose dragover was canceled).
    var isBody = target === document.body ||
      target === document.documentElement;
    if (!isBody && dnd.target !== target) {
      // dragenter at the new target fires before dragleave at
      // the previous one (round 9 verification: BiDi
      // pointer_mouse_drag draggable[300/800] order).
      __rapidon_drag_dispatch(target, 'dragenter', src, dnd.dt);
      if (dnd.target && dnd.target.isConnected) {
        __rapidon_drag_dispatch(dnd.target, 'dragleave', src, dnd.dt);
      }
      dnd.target = target;
    }
    if (dnd.target) {
      dnd.dropAllowed =
        !__rapidon_drag_dispatch(dnd.target, 'dragover', src, dnd.dt);
    }
  }
}
function __rapidon_pointer_down(src, button){
  var target = src.target || __rapidon_hit(src.x, src.y);
  src.target = target;
  src.buttons |= __rapidon_button_mask(button);
  src.downTarget = target;
  src.downX = src.x; src.downY = src.y;
  src.downTime = Date.now();
  if (src.pointerType === 'pen') src.hoverLost = true;
  __rapidon_mouse_dispatch(target, 'pointerdown', src, button, 1, null);
  var allowed = __rapidon_mouse_dispatch(target, 'mousedown', src, button, 1, null);
  if (allowed && button === 0) {
    var focusable = target.closest
      ? target.closest('input, textarea, select, button, a[href], ' +
                       '[tabindex], [contenteditable]') : null;
    if (focusable && !focusable.disabled) {
      window.__rapidon_pointer_focusing = true;
      try { focusable.focus(); } catch (e) {}
      window.__rapidon_pointer_focusing = false;
    }
    else if (document.activeElement && document.activeElement !== document.body) {
      document.activeElement.blur();
    }
  }
}
function __rapidon_pointer_up(src, button){
  var state = __rapidon_input_state();
  var target = src.target || __rapidon_hit(src.x, src.y);
  src.buttons &= ~__rapidon_button_mask(button);
  __rapidon_mouse_dispatch(target, 'pointerup', src, button, 1, null);
  __rapidon_mouse_dispatch(target, 'mouseup', src, button, 1, null);
  var downTarget = src.downTarget;
  src.downTarget = null;
  if (state.dnd && button === 0) {
    var dnd = state.dnd;
    state.dnd = null;
    if (dnd.dropAllowed && dnd.target && dnd.target.isConnected) {
      __rapidon_drag_dispatch(dnd.target, 'drop', src, dnd.dt);
      dnd.dt.dropEffect = 'move';
    }
    __rapidon_drag_dispatch(dnd.source, 'dragend', src, dnd.dt);
    return;
  }
  if (!downTarget) return;
  var clickTarget = target;
  if (downTarget !== target) {
    var downChain = __rapidon_chain(downTarget);
    var upChain = __rapidon_chain(target);
    clickTarget = null;
    for (var i = 0; i < upChain.length; i++) {
      if (downChain.indexOf(upChain[i]) !== -1) { clickTarget = upChain[i]; break; }
    }
    if (!clickTarget) return;
  }
  if (button === 2) {
    __rapidon_mouse_dispatch(clickTarget, 'contextmenu', src, 2, 0, null);
    return;
  }
  if (button !== 0) {
    __rapidon_mouse_dispatch(clickTarget, 'auxclick', src, button, 1, null);
    if (button === 1) {
      var anchor = clickTarget.closest ? clickTarget.closest('a[href]') : null;
      if (anchor && anchor.href &&
          typeof window.__rapidon_queue_open === 'function') {
        window.__rapidon_queue_open(anchor.href, '_blank');
      }
    }
    return;
  }
  // Click count chains on the pointerdown moment and place:
  // a second press within the double-click interval and a few
  // pixels of the first is detail 2 (even if a pause after the
  // second press delays the release past the interval), a
  // third is detail 3, and moving away resets the chain.
  var downTime = src.downTime || Date.now();
  var detail = 1;
  if (state.lastClick && state.lastClick.target === clickTarget &&
      downTime - state.lastClick.time < 500 &&
      Math.hypot(src.downX - state.lastClick.x,
                 src.downY - state.lastClick.y) <= 4) {
    detail = state.lastClick.detail + 1;
  }
  state.lastClick = {target: clickTarget, time: downTime,
                     x: src.downX, y: src.downY, detail: detail};
  var allowed = __rapidon_mouse_dispatch(clickTarget, 'click', src, 0, detail, null);
  if (allowed) {
    var mods = state.modifiers;
    var link = clickTarget.closest ? clickTarget.closest('a[href]') : null;
    if (link && (mods.control || mods.meta) &&
        typeof window.__rapidon_queue_open === 'function') {
      window.__rapidon_queue_open(link.href, '_blank');
    } else {
      __rapidon_activate(clickTarget);
    }
  }
  if (detail === 2) {
    __rapidon_mouse_dispatch(clickTarget, 'dblclick', src, 0, 2, null);
  }
  if (detail >= 3) {
    // Triple click selects the paragraph/block text, as a
    // real browser's triple-click selection does.
    try {
      var block = clickTarget.closest
        ? clickTarget.closest('p, div, li, td, th, h1, h2, h3, h4, h5, h6, blockquote, pre')
        : null;
      var selTarget = block || clickTarget;
      if (selTarget && window.getSelection && document.createRange &&
          !__rapidon_is_editable(selTarget)) {
        var range = document.createRange();
        range.selectNodeContents(selTarget);
        var sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(range);
      }
    } catch (e) {}
  }
}
function __rapidon_wheel(src, x, y, deltaX, deltaY){
  if (x < 0 || y < 0 || x > window.innerWidth ||
      y > window.innerHeight) {
    throw __rapidon_error('move target out of bounds',
      'wheel origin (' + x + ',' + y + ') is outside the viewport ' +
      window.innerWidth + 'x' + window.innerHeight);
  }
  var target = __rapidon_hit(x, y);
  var state = __rapidon_input_state();
  var init = __rapidon_modifier_init(state);
  init.bubbles = true; init.cancelable = true; init.composed = true;
  init.view = window; init.clientX = x; init.clientY = y;
  init.deltaX = deltaX; init.deltaY = deltaY; init.deltaMode = 0;
  var allowed = __rapidon_dispatch(target, new WheelEvent('wheel', init));
  if (!allowed) return;
  var node = target;
  while (node && node !== document.documentElement) {
    // Only a real scroll container consumes the wheel delta:
    // an overflow:visible box whose content overflows reports
    // scrollHeight > clientHeight yet cannot scroll, and
    // swallowing the delta there breaks scroll chaining to
    // the ancestor/document scroller.
    var cs = null;
    try { cs = getComputedStyle(node); } catch (e) {}
    var scrollableY = cs && /^(auto|scroll|overlay)$/.test(cs.overflowY);
    var scrollableX = cs && /^(auto|scroll|overlay)$/.test(cs.overflowX);
    if ((deltaY && scrollableY &&
         node.scrollHeight > node.clientHeight) ||
        (deltaX && scrollableX &&
         node.scrollWidth > node.clientWidth)) {
      var beforeX = node.scrollLeft, beforeY = node.scrollTop;
      node.scrollBy(deltaX, deltaY);
      if (node.scrollLeft !== beforeX || node.scrollTop !== beforeY) {
        var scrolledNode = node;
        setTimeout(function() {
          __rapidon_dispatch(scrolledNode, new Event('scrollend',
            {bubbles:true, composed:true}));
        }, 0);
        return;
      }
      // At the scroll boundary the leftover delta chains to
      // the next ancestor scroller instead of vanishing.
    }
    node = node.parentElement ||
      ((node.getRootNode && node.getRootNode().host) || null);
  }
  var beforeWinX = window.scrollX, beforeWinY = window.scrollY;
  window.scrollBy(deltaX, deltaY);
  if (window.scrollX !== beforeWinX || window.scrollY !== beforeWinY) {
    setTimeout(function() {
      __rapidon_dispatch(document, new Event('scrollend',
        {bubbles:true, composed:true}));
    }, 0);
  }
}
function __rapidon_touch_point(src, kind){
  var props = src.props || {};
  return {id: src.pointerId, x: src.x, y: src.y,
    radiusX: props.width !== undefined ? props.width / 2 : 1,
    radiusY: props.height !== undefined ? props.height / 2 : 1,
    width: props.width, height: props.height,
    pressure: props.pressure,
    tangentialPressure: props.tangentialPressure,
    tiltX: props.tiltX, tiltY: props.tiltY, twist: props.twist,
    altitudeAngle: props.altitudeAngle,
    azimuthAngle: props.azimuthAngle,
    force: kind === 'touchEnd' || kind === 'touchCancel' ? 0
      : (props.pressure !== undefined ? props.pressure : 1)};
}
function __rapidon_touch_flush(){
  var state = __rapidon_input_state();
  var batch = state.touchBatch;
  state.touchBatch = null;
  if (!batch || batch.length === 0) return;
  if (typeof window.__obscura_dispatchTouch !== 'function') {
    throw __rapidon_error('unsupported operation',
      'touch input surface is not installed in this document');
  }
  var mods = state.modifiers;
  var bits = (mods.alt ? 1 : 0) | (mods.control ? 2 : 0) |
             (mods.meta ? 4 : 0) | (mods.shift ? 8 : 0);
  // Group consecutive same-kind touches: pointers released in
  // one tick are removed at the same moment, so their
  // touchend events report every changed touch point.
  var i = 0;
  while (i < batch.length) {
    var kind = batch[i].kind;
    var points = [];
    var srcs = [];
    while (i < batch.length && batch[i].kind === kind &&
           srcs.indexOf(batch[i].src) === -1) {
      points.push(batch[i].point);
      srcs.push(batch[i].src);
      i++;
    }
    // The engine touch surface owns the pointer sequence:
    // pointerup (then out/leave for a non-hover pointer), or
    // pointercancel when a scroll gesture took over. A manual
    // pointerup here would duplicate the engine's.
    if (kind === 'touchEnd') {
      srcs.forEach(function(src) { src.buttons = 0; });
    }
    window.__obscura_dispatchTouch(kind, points, bits, 0, 0);
  }
}
function __rapidon_touch_dispatch(src, kind){
  // Real TouchEvents via the engine's touch surface (L4): it
  // fires pointer events + touchstart/move/end/cancel with
  // touches/targetTouches/changedTouches and tap activation.
  // Inside a tick, touches batch so simultaneous pointers
  // dispatch as one device moment.
  var state = __rapidon_input_state();
  var entry = {src: src, kind: kind,
               point: __rapidon_touch_point(src, kind)};
  if (state.touchBatch) {
    state.touchBatch.push(entry);
    return;
  }
  state.touchBatch = [entry];
  __rapidon_touch_flush();
}
function __rapidon_element_center(el){
  // W3C in-view centre point: the centre of the visible part,
  // without scrolling an already-visible element (scrolling a
  // scrolled frame's element would move the frame). Only an
  // element with no visible part is scrolled into view first.
  var point = __rapidon_clipped_center(el);
  if (point) return point;
  if (el.scrollIntoView) {
    try { el.scrollIntoView({block:'center', inline:'center'}); } catch (e) {}
  }
  point = __rapidon_clipped_center(el);
  if (point) return point;
  var rect = __rapidon_rect(el);
  return {x: rect.x + rect.width / 2, y: rect.y + rect.height / 2};
}
function __rapidon_duration_steps(duration){
  if (!duration || duration <= 0) return 1;
  return Math.max(2, Math.min(20, Math.round(duration / 16)));
}
function __rapidon_perform_tick(actions){
  var state = __rapidon_input_state();
  state.touchBatch = [];
  try {
  // Resolve a pointerMove/wheel action to absolute coordinates
  // (and its source) without dispatching, so duration actions
  // in one tick can be interleaved step by step.
  function pointerFor(action) {
    var src = state.pointers[action.sourceId];
    if (src) {
      // Pointer properties are per-action: unspecified ones
      // take their defaults, they do not persist.
      src.props = {};
      ['width','height','pressure','tangentialPressure','tiltX',
       'tiltY','twist','altitudeAngle','azimuthAngle'].forEach(
        function(key) {
          if (action[key] !== undefined) src.props[key] = action[key];
        });
    }
    if (!src) {
      src = state.pointers[action.sourceId] = {
        x: 0, y: 0, buttons: 0, target: null, downTarget: null,
        downX: 0, downY: 0,
        pointerId: state.nextPointerId++,
        pointerType: action.pointerType || 'mouse',
        isPrimary: Object.keys(state.pointers).length === 0
      };
    }
    if (action.pointerType) src.pointerType = action.pointerType;
    return src;
  }
  function moveTarget(action, src) {
    var x = action.x, y = action.y;
    if (action.origin === 'pointer') { x += src.x; y += src.y; }
    else if (action.originElement) {
      var center = __rapidon_element_center(
        __rapidon_get(action.originElement));
      x += center.x; y += center.y;
    }
    return {x: x, y: y};
  }
  function dispatchMove(src, x, y) {
    if (src.pointerType === 'touch' && src.touchActive) {
      src.x = x; src.y = y; src.touchMoved = true;
      __rapidon_touch_dispatch(src, 'touchMove');
    } else if (src.pointerType === 'touch') {
      if (x < 0 || y < 0 || x > window.innerWidth ||
          y > window.innerHeight) {
        throw __rapidon_error('move target out of bounds',
          'pointer move to (' + x + ',' + y +
          ') is outside the viewport ' +
          window.innerWidth + 'x' + window.innerHeight);
      }
      // Touch has no hover: a move with no contact only
      // repositions the pointer (over/enter fire at touch
      // start, out/leave at touch end).
      src.x = x; src.y = y;
      src.target = __rapidon_hit(x, y);
    } else if ((src.buttons & 1) && src.downTarget &&
               src.downTarget.closest &&
               src.downTarget.closest('[draggable="true"]')) {
      // A held-button move over a draggable element is a
      // continuous drag, not a teleport: intermediate points
      // are what start the drag near the source and carry it
      // across the elements in between (dragstart, dragover
      // at the source, dragenter at the drop target), even
      // when the move action itself has duration 0.
      var dist = Math.hypot(x - src.x, y - src.y);
      var steps = Math.max(1, Math.min(64, Math.ceil(dist / 8)));
      var fromX = src.x, fromY = src.y;
      for (var step = 1; step <= steps; step++) {
        __rapidon_pointer_move(src,
          fromX + (x - fromX) * step / steps,
          fromY + (y - fromY) * step / steps);
      }
    } else {
      __rapidon_pointer_move(src, x, y);
    }
  }
  function wheelTarget(action) {
    var wx = action.x, wy = action.y;
    if (action.originElement) {
      var center = __rapidon_element_center(
        __rapidon_get(action.originElement));
      wx += center.x; wy += center.y;
    }
    return {x: wx, y: wy};
  }
  // A move/scroll with a duration is split into incremental
  // events over that duration (the driver already waited the
  // duration before the tick); steps of simultaneous duration
  // actions interleave within the tick.
  function performDurationGroup(group) {
    var steps = 1;
    group.forEach(function(item) {
      steps = Math.max(steps,
        __rapidon_duration_steps(item.action.duration));
    });
    for (var step = 1; step <= steps; step++) {
      group.forEach(function(item) {
        var action = item.action;
        if (action.sourceType === 'wheel') {
          var totalX = action.deltaX, totalY = action.deltaY;
          var doneX = Math.round(totalX * (step - 1) / steps);
          var doneY = Math.round(totalY * (step - 1) / steps);
          var nextX = Math.round(totalX * step / steps);
          var nextY = Math.round(totalY * step / steps);
          if (nextX !== doneX || nextY !== doneY || step === steps) {
            __rapidon_wheel(null, item.target.x, item.target.y,
                           nextX - doneX, nextY - doneY);
          }
        } else {
          var src = item.src;
          var x = item.fromX + (item.target.x - item.fromX) * step / steps;
          var y = item.fromY + (item.target.y - item.fromY) * step / steps;
          if (step === steps) { x = item.target.x; y = item.target.y; }
          dispatchMove(src, x, y);
        }
      });
    }
  }
  for (var i = 0; i < actions.length; i++) {
    var action = actions[i];
    if (action.type === 'pause') continue;
    if (action.sourceType === 'key') {
      var info = __rapidon_key_info(action.value, state.modifiers.shift);
      if (action.type === 'keyDown') __rapidon_key_down(info, state);
      else if (action.type === 'keyUp' &&
               state.pressedKeys[info.key]) {
        // A keyUp for a key that is not down sends no event
        // (W3C input state: only pressed keys can be released).
        __rapidon_key_up(info, state);
      }
      continue;
    }
    var isDuration = (action.sourceType === 'wheel' &&
                      action.type === 'scroll') ||
                     (action.sourceType === 'pointer' &&
                      action.type === 'pointerMove');
    if (isDuration) {
      var group = [];
      var seen = {};
      for (var j = i; j < actions.length; j++) {
        var other = actions[j];
        var otherDuration = (other.sourceType === 'wheel' &&
                             other.type === 'scroll') ||
                            (other.sourceType === 'pointer' &&
                             other.type === 'pointerMove');
        if (!otherDuration || seen[other.sourceId]) break;
        seen[other.sourceId] = true;
        if (other.sourceType === 'wheel') {
          group.push({action: other, target: wheelTarget(other)});
        } else {
          var osrc = pointerFor(other);
          group.push({action: other, src: osrc,
                      fromX: osrc.x, fromY: osrc.y,
                      target: moveTarget(other, osrc)});
        }
      }
      performDurationGroup(group);
      i += group.length - 1;
      continue;
    }
    if (action.sourceType === 'wheel') continue;
    // pointer source
    var src = pointerFor(action);
    if (action.type === 'pointerDown') {
      if (src.pointerType === 'touch') {
        src.buttons |= 1; src.touchActive = true;
        src.touchMoved = false;
        src.downTarget = __rapidon_hit(src.x, src.y);
        src.downX = src.x; src.downY = src.y;
        src.downTime = Date.now();
        __rapidon_touch_dispatch(src, 'touchStart');
      } else {
        __rapidon_pointer_down(src, action.button || 0);
      }
    } else if (action.type === 'pointerUp') {
      if (src.pointerType === 'touch') {
        if (!src.touchActive) continue;
        __rapidon_touch_dispatch(src, 'touchEnd');
        src.buttons = 0; src.touchActive = false;
      } else {
        __rapidon_pointer_up(src, action.button || 0);
      }
    } else if (action.type === 'pointerCancel') {
      if (src.pointerType === 'touch' && src.touchActive) {
        __rapidon_touch_dispatch(src, 'touchCancel');
        src.buttons = 0; src.touchActive = false;
      } else {
        var target = src.target || __rapidon_hit(src.x, src.y);
        src.buttons = 0;
        src.downTarget = null;
        __rapidon_mouse_dispatch(target, 'pointercancel', src, -1, 0, null);
      }
    }
  }
  } finally {
    __rapidon_touch_flush();
  }
  return true;
}
function __rapidon_release_actions(){
  var state = __rapidon_input_state();
  // Release in reverse press order, as a real keyboard does
  // when keys come up together.
  var keys = Object.keys(state.pressedKeys);
  for (var i = keys.length - 1; i >= 0; i--) {
    __rapidon_key_up(state.pressedKeys[keys[i]], state);
  }
  Object.keys(state.pointers).forEach(function(id) {
    var src = state.pointers[id];
    if (src.pointerType === 'touch' && src.touchActive) {
      try { __rapidon_touch_dispatch(src, 'touchCancel'); } catch (e) {}
      src.buttons = 0; src.touchActive = false; src.downTarget = null;
      return;
    }
    [0, 1, 2, 3, 4].forEach(function(button) {
      if (src.buttons & __rapidon_button_mask(button)) {
        __rapidon_pointer_up(src, button);
      }
    });
  });
  state.modifiers = {shift:false, control:false, alt:false, meta:false};
  state.dnd = null;
  // Release resets the input state: pointer position returns
  // to the viewport origin and the click-count chain clears,
  // so the next sequence starts from a known state.
  state.pointers = {};
  state.lastClick = null;
  return true;
}
"#;

/// One browsing context (tab). Not `Send`: keep it on one thread.
/// Validate an operator-driven `file://` navigation (round 7
/// task 4). Read-only by construction: the engine's file loader
/// only reads. Rejected here, as `invalid argument`, before any
/// file is touched:
///
/// - no operator opt-in (`allow_file_access` off);
/// - a non-local host (`file://evil.example/...` is a remote/UNC
///   read in some engines, never a local file);
/// - credentials or a port (meaningless for local files, a sign
///   of a smuggled URL);
/// - any `..` path segment in the *raw* URL, percent-encoded or
///   not. The URL parser normalizes `..` away, so checking the
///   parsed path would see nothing; the raw segments are what
///   the client actually asked for, and traversal spelling is
///   refused outright instead of silently resolved. (There is
///   no sandbox root to traverse out of — an opted-in operator
///   may open any absolute path, exactly like ChromeDriver —
///   but a client must spell the path it means.)
/// - a path that is not a local file path. A directory is a
///   real navigation (Chrome serves a directory listing and
///   keeps the file:// URL); the loader renders that listing.
fn validate_file_url(
    parsed: &url::Url,
    raw: &str,
    allow_file_access: bool,
) -> Result<()> {
    if !allow_file_access {
        return Err(EngineError::InvalidArgument(format!(
            "file:// navigation is disabled; start the driver with \
             --allow-file-access (or --allow-private-network for \
             local testing) to opt in: {raw}"
        )));
    }
    match parsed.host() {
        None => {}
        Some(url::Host::Domain(domain))
            if domain.is_empty() || domain.eq_ignore_ascii_case("localhost") => {}
        Some(host) => {
            return Err(EngineError::InvalidArgument(format!(
                "file:// URL host {host} is not local; only \
                 file:///path and file://localhost/path are allowed: {raw}"
            )))
        }
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
    {
        return Err(EngineError::InvalidArgument(format!(
            "file:// URL must not carry credentials or a port: {raw}"
        )));
    }
    // Raw path: everything after the authority, before ? or #.
    let after_scheme = raw.split_once(':').map(|(_, rest)| rest).unwrap_or("");
    let raw_path = after_scheme
        .strip_prefix("//")
        .map(|rest| match rest.find('/') {
            Some(index) => &rest[index..],
            None => "",
        })
        .unwrap_or(after_scheme);
    let raw_path = raw_path
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    for segment in raw_path.split(['/', '\\']) {
        // One percent-decoding pass: %2e%2e is `..`; %252e%252e
        // decodes to the literal filename %2e%2e, which is safe.
        let decoded = percent_decode_segment(segment);
        if decoded == ".." {
            return Err(EngineError::InvalidArgument(format!(
                "file:// URL must not contain .. path segments: {raw}"
            )));
        }
    }
    parsed.to_file_path().map_err(|_| {
        EngineError::InvalidArgument(format!(
            "file:// URL is not a local file path: {raw}"
        ))
    })?;
    Ok(())
}

/// Minimal percent-decoding for one path segment (traversal check
/// only; invalid escapes stay literal).
fn percent_decode_segment(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && (bytes[i + 1] as char).is_ascii_hexdigit()
            && (bytes[i + 2] as char).is_ascii_hexdigit()
        {
            let hex = &segment[i + 1..i + 3];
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

/// One joint session-history entry: the top document URL plus
/// every child context's URL. A frame navigation appends an
/// entry with the same top URL, so Back traverses the frame
/// instead of leaving the page (HTML joint session history).
#[derive(Clone, PartialEq)]
struct JointEntry {
    top: String,
    // Frames are keyed by structural path (sibling indices
    // from the top document), not context id: navigating an
    // ancestor frame recreates descendant contexts with new
    // ids, and keying by id made the recreated state look
    // like a new entry that truncated forward history.
    frames: Vec<(Vec<usize>, String)>,
}

pub struct Page {
    inner: ObscuraPage,
    dialogs: DialogHandle,
    capture: Arc<CaptureState>,
    emulation: Arc<Mutex<EmulationState>>,
    intercept: Arc<Mutex<InterceptState>>,
    behavior: String,
    intercept_wired: bool,
    clipboard_synced_version: u64,
    next_element: u64,
    async_counter: u64,
    /// Stack of child frame ids (engine realm ids) from the top
    /// document down to the current frame. Empty = top-level.
    frame_stack: Vec<u32>,
    /// Browsing-context ids parallel to `frame_stack`. A context
    /// is stable across its document navigations while the realm
    /// frame id is replaced, so the classic current frame follows
    /// the context: switching to a still-loading frame binds its
    /// initial about:blank realm, and evaluation after the load
    /// commits must reach the new realm, not the retired one.
    frame_context_stack: Vec<u32>,
    /// Element id -> frame id it was found in (`None` = top), so a
    /// handle used from another frame reports stale like W3C.
    element_frames: HashMap<String, Option<u32>>,
    /// Crash audit: when set, the next `eval_protocol` runs under a
    /// V8 watchdog that terminates execution after this budget.
    /// Set only around *user* script (execute_sync/execute_async):
    /// before this, `while(true){}` or a catastrophic regex in
    /// execute/sync wedged the session thread forever — the W3C
    /// script timeout was stored but never enforced on sync script.
    /// Internal DOM evaluations stay unarmed so a modal dialog
    /// waiting on the user is not terminated from under them.
    eval_watchdog: Option<Duration>,
    joint_history: Vec<JointEntry>,
    joint_index: usize,
    dialog_owner: Arc<Mutex<String>>,
    /// Driver-supplied preload scripts (BiDi
    /// script.addPreloadScript) run by the engine preload
    /// before any page script, after the engine's own
    /// preload (round 9 verification: post-load injection
    /// ran them after page scripts, breaking script order
    /// once load-time console capture existed).
    extra_preload_scripts: Vec<String>,
}

impl Page {
    pub fn dialog_handle(&self) -> DialogHandle {
        self.dialogs.clone()
    }

    /// Label dialogs raised by this page with the driver
    /// context that owns them (window handle or frame context).
    pub fn set_dialog_owner(&self, label: &str) {
        *self.dialog_owner.lock().unwrap() = label.to_string();
    }

    pub fn capture(&self) -> &Arc<CaptureState> {
        &self.capture
    }

    pub fn viewport(&self) -> (f32, f32) {
        self.inner.viewport
    }

    pub fn set_viewport(&mut self, width: f32, height: f32) {
        self.inner.set_viewport((width.max(1.0), height.max(1.0)));
    }

    pub async fn set_extra_http_headers(
        &mut self,
        headers: std::collections::HashMap<String, String>,
    ) {
        self.inner.http_client.set_extra_headers(headers).await;
    }

    pub fn set_screen(&mut self, width: f32, height: f32) {
        self.inner
            .set_screen_size_override(Some((width.max(1.0), height.max(1.0))), false);
    }

    /// BiDi emulation.setScreenSettingsOverride (round 100%,
    /// C1): Some = emulated screen area for this page,
    /// None = back to the engine/config default.
    pub fn set_screen_override(&mut self, size: Option<(f32, f32)>) {
        self.inner.set_screen_size_override(
            size.map(|(w, h)| (w.max(1.0), h.max(1.0))),
            size.is_some(),
        );
    }

    /// Wire User-Agent for this page's requests (BiDi
    /// emulation.setUserAgentOverride, round 100% C1). The
    /// live document's navigator.userAgent is the preload
    /// getter; future documents read this at JS init.
    pub async fn set_user_agent_wire(&mut self, ua: &str) {
        self.inner.http_client.set_user_agent(ua).await;
    }

    /// Local fingerprint self-check (E10): JS identity surfaces
    /// plus the last captured request's wire headers, with
    /// named consistency verdicts. No external service involved.
    pub async fn fingerprint_json(&mut self) -> Result<Value> {
        let js = self
            .execute_sync(
                "var uad = navigator.userAgentData || null;\
                 return {\
                   userAgent: navigator.userAgent,\
                   platform: navigator.platform,\
                   language: navigator.language,\
                   languages: navigator.languages,\
                   maxTouchPoints: navigator.maxTouchPoints,\
                   hardwareConcurrency: navigator.hardwareConcurrency,\
                   deviceMemory: navigator.deviceMemory || null,\
                   webdriver: navigator.webdriver,\
                   vendor: navigator.vendor,\
                   screen: {width: screen.width, height: screen.height,\
                     availWidth: screen.availWidth,\
                     availHeight: screen.availHeight,\
                     colorDepth: screen.colorDepth,\
                     pixelDepth: screen.pixelDepth},\
                   viewport: {width: window.innerWidth,\
                     height: window.innerHeight,\
                     devicePixelRatio: window.devicePixelRatio},\
                   userAgentData: uad ? {\
                     brands: uad.brands, mobile: uad.mobile,\
                     platform: uad.platform} : null,\
                   timezone: Intl.DateTimeFormat().resolvedOptions().timeZone\
                 };",
                &json!([]),
            )
            .await?;
        let requests = self.capture.requests_json();
        let last = requests
            .as_array()
            .and_then(|items| {
                items.iter().rev().find(|item| {
                    item.get("pending").and_then(|v| v.as_bool()) == Some(false)
                })
            })
            .cloned()
            .unwrap_or(Value::Null);
        let headers = last.get("headers").cloned().unwrap_or(json!({}));
        let header = |name: &str| -> Option<String> {
            headers.as_object().and_then(|map| {
                map.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .and_then(|(_, v)| v.as_str().map(|s| s.to_string()))
            })
        };
        let js_ua = js.get("userAgent").and_then(|v| v.as_str()).unwrap_or("");
        let wire_ua = header("user-agent");
        let chrome_major = js_ua
            .split("Chrome/")
            .nth(1)
            .and_then(|rest| rest.split('.').next())
            .unwrap_or("")
            .to_string();
        let sec_ch_ua = header("sec-ch-ua");
        let brands = js
            .get("userAgentData")
            .and_then(|u| u.get("brands"))
            .and_then(|b| b.as_array())
            .cloned()
            .unwrap_or_default();
        let brand_versions: Vec<String> = brands
            .iter()
            .filter_map(|b| {
                b.get("version").and_then(|v| v.as_str()).map(|s| s.to_string())
            })
            .collect();
        let mut mismatches: Vec<String> = Vec::new();
        if let Some(wire) = &wire_ua {
            if wire != js_ua {
                mismatches.push(format!(
                    "wire User-Agent {wire:?} != navigator.userAgent {js_ua:?}"
                ));
            }
        }
        if !chrome_major.is_empty() {
            if let Some(hints) = &sec_ch_ua {
                if !hints.contains(&format!("v=\"{chrome_major}\"")) {
                    mismatches.push(format!(
                        "sec-ch-ua {hints:?} lacks Chrome major {chrome_major}"
                    ));
                }
            }
            if !brand_versions.is_empty()
                && !brand_versions.iter().any(|v| v == &chrome_major)
            {
                mismatches.push(format!(
                    "userAgentData brands {brand_versions:?} lack Chrome major {chrome_major}"
                ));
            }
        }
        let js_platform = js
            .get("userAgentData")
            .and_then(|u| u.get("platform"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if let Some(hint_platform) = header("sec-ch-ua-platform") {
            let unquoted = hint_platform.trim_matches('"');
            if !js_platform.is_empty() && unquoted != js_platform {
                mismatches.push(format!(
                    "sec-ch-ua-platform {unquoted:?} != userAgentData.platform {js_platform:?}"
                ));
            }
        }
        Ok(json!({
            "js": js,
            "lastRequest": {
                "url": last.get("url"),
                "method": last.get("method"),
                "headers": headers,
            },
            "chromeMajor": chrome_major,
            "consistent": mismatches.is_empty(),
            "mismatches": mismatches,
        }))
    }

    // -- navigation ---------------------------------------------------

    /// Whether the JS runtime (V8 isolate + engine bootstrap) has
    /// been initialised for the current document yet.
    pub fn has_js(&self) -> bool {
        self.inner.has_js()
    }

    /// Initialise the JS runtime on about:blank if it has not run
    /// yet. Session creation defers this (lazy init): creating a
    /// session and immediately navigating would otherwise pay the
    /// ~1MB engine bootstrap parse twice — once for about:blank,
    /// once for the real document. The first command that needs
    /// script execution pays it once, exactly as before.
    pub async fn ensure_js(&mut self) -> Result<()> {
        if self.inner.has_js() {
            return Ok(());
        }
        self.goto(
            "about:blank",
            Some(Duration::from_secs(10)),
            WaitStrategy::Load,
        )
        .await
    }

    pub async fn goto(
        &mut self,
        url: &str,
        page_load_timeout: Option<Duration>,
        wait: WaitStrategy,
    ) -> Result<()> {
        let parsed = url::Url::parse(url)
            .map_err(|e| EngineError::InvalidArgument(format!("invalid URL {url:?}: {e}")))?;
        match parsed.scheme() {
            "http" | "https" | "about" | "data" => {}
            // Round 7 task 4: read-only local files, operator
            // opt-in only (see EngineConfig::allow_file_access).
            // The engine re-checks the same opt-in at navigation
            // and at the file loader, and a web origin can never
            // JS-navigate into file://, so this arm cannot be
            // reached by page script.
            "file" => validate_file_url(
                &parsed,
                url,
                self.inner.context.allow_file_access,
            )?,
            other => {
                return Err(EngineError::InvalidArgument(format!(
                    "unsupported URL scheme {other:?} \
                     (http, https, about, data, file only)"
                )))
            }
        }
        let previous_url = self.url();
        if let Some(timeout) = page_load_timeout {
            self.inner.set_navigation_timeout(timeout);
        }
        // The next document must embed the current emulation
        // snapshot, not the one from page creation.
        let timing = std::env::var_os("RAPIDON_TIMING").is_some();
        let goto_started = std::time::Instant::now();
        self.refresh_preload();
        if timing {
            eprintln!(
                "rapidon-timing goto refresh_preload {:.1}ms",
                goto_started.elapsed().as_secs_f64() * 1000.0
            );
        }
        let wait_until = match wait {
            WaitStrategy::Load => WaitUntil::Load,
            WaitStrategy::DomContentLoaded => WaitUntil::DomContentLoaded,
            WaitStrategy::None => WaitUntil::Commit,
        };
        self.inner
            .navigate_with_wait(url, wait_until)
            .await
            .map_err(|e| {
                let msg = e.to_string();
                if msg.contains("deadline") || msg.contains("timed out") {
                    EngineError::Timeout(format!("navigation to {url} timed out: {msg}"))
                } else if msg.starts_with("Invalid URL") {
                    EngineError::InvalidArgument(msg)
                } else {
                    EngineError::Navigation(format!("failed to navigate to {url}: {msg}"))
                }
            })?;
        // Let load-time fetch/timers settle so capture and DOM reads
        // right after goto see the finished page. Returns early when
        // the event loop goes quiescent.
        if timing {
            eprintln!(
                "rapidon-timing goto navigate {:.1}ms",
                goto_started.elapsed().as_secs_f64() * 1000.0
            );
        }
        // eager returns at DOMContentLoaded and none at commit:
        // no settle tail for either (C22). The deferred load
        // phase of a none navigation finishes on the next
        // settle() a later command performs.
        if wait == WaitStrategy::Load {
            self.inner.settle(1_500).await;
        }
        if timing {
            eprintln!(
                "rapidon-timing goto settle-done {:.1}ms",
                goto_started.elapsed().as_secs_f64() * 1000.0
            );
        }
        // Top-level navigation resets the current frame to the top
        // document (W3C: navigate acts on the top-level context).
        self.clear_frame_stack();
        self.element_frames.clear();
        self.record_joint_history();
        // Navigation API activation for the new document:
        // navigating to the same URL replaces the entry.
        let kind = if previous_url == url { "replace" } else { "push" };
        self.set_navigation_activation(kind, &previous_url);
        Ok(())
    }

    /// Set `navigation.activation` on the current document.
    fn set_navigation_activation(&mut self, kind: &str, from_url: &str) {
        let kind_js = serde_json::to_string(kind).unwrap();
        let from_js = serde_json::to_string(from_url).unwrap();
        let body = format!(
            "try {{ if (window.navigation) {{ \
               var entry = {{url: location.href, key: '', id: '', \
                             index: -1, sameDocument: false}}; \
               Object.defineProperty(window.navigation, 'activation', \
                 {{value: {{navigationType: {kind_js}, \
                            from: {{url: {from_js}, key: '', id: '', \
                                    index: -1, sameDocument: false}}, \
                            entry: entry}}, \
                   configurable: true}}); \
             }} }} catch (e) {{}} \
             return {{ok:true, value:null}};"
        );
        let _ = self.eval_protocol(&body);
    }

    fn joint_snapshot(&mut self) -> JointEntry {
        let top = self.url();
        let contexts = self.child_contexts();
        let mut frames: Vec<(Vec<usize>, String)> = contexts
            .iter()
            .map(|context| {
                (Self::joint_path(&contexts, context), context.url.clone())
            })
            .collect();
        frames.sort();
        JointEntry { top, frames }
    }

    /// Structural path of a child context: sibling index at
    /// each level from the top document down.
    fn joint_path(
        contexts: &[FrameContextInfo],
        context: &FrameContextInfo,
    ) -> Vec<usize> {
        let mut path = Vec::new();
        let mut current = context;
        loop {
            let siblings: Vec<&FrameContextInfo> = contexts
                .iter()
                .filter(|c| c.parent_context_id == current.parent_context_id)
                .collect();
            let index = siblings
                .iter()
                .position(|c| c.context_id == current.context_id)
                .unwrap_or(0);
            path.push(index);
            if current.parent_context_id != 0 {
                match contexts
                    .iter()
                    .find(|c| c.context_id == current.parent_context_id)
                {
                    Some(parent_context) => current = parent_context,
                    None => break,
                }
            } else {
                break;
            }
        }
        path.reverse();
        path
    }

    /// Append the current joint state if it differs from the
    /// entry under the cursor (truncating forward entries).
    /// Called after driver navigations and lazily at traversal
    /// time, which is where page-initiated frame navigations
    /// (iframe.src set by script, link clicks inside frames)
    /// become history entries.
    fn record_joint_history(&mut self) {
        let snapshot = self.joint_snapshot();
        if self.joint_history.is_empty() {
            self.joint_history.push(snapshot);
            self.joint_index = 0;
            return;
        }
        if self.joint_history[self.joint_index] == snapshot {
            return;
        }
        // The first real navigation replaces the initial
        // about:blank joint entry (new window/tab), mirroring
        // the page session history.
        if self.joint_history.len() == 1
            && self.joint_index == 0
            && self.joint_history[0].top == "about:blank"
            && self.joint_history[0].frames.is_empty()
            && snapshot.top != "about:blank"
        {
            self.joint_history[0] = snapshot;
            return;
        }
        // State already equals the forward entry (a same-document
        // traversal moved it there): advance the cursor instead
        // of truncating the forward history we are about to use.
        if self.joint_history.get(self.joint_index + 1) == Some(&snapshot) {
            self.joint_index += 1;
            return;
        }
        self.joint_history.truncate(self.joint_index + 1);
        self.joint_history.push(snapshot);
        self.joint_index = self.joint_history.len() - 1;
    }

    /// Frame-only difference between two joint entries, as
    /// (context_id, url in `target`) pairs. `None` when the top
    /// document differs or a changed context no longer exists.
    fn joint_frame_diff(
        &mut self,
        from: &JointEntry,
        target: &JointEntry,
    ) -> Option<Vec<(u32, String)>> {
        if from.top != target.top {
            return None;
        }
        let contexts = self.child_contexts();
        let mut diff = Vec::new();
        for (path, url) in &target.frames {
            let before = from
                .frames
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, url)| url);
            // Contexts present in only one entry are descendants
            // recreated by navigating their ancestor frame (or a
            // sibling inserted since); they do not block the
            // traversal of the contexts both entries share.
            if let Some(before) = before {
                if before != url {
                    let context_id = contexts
                        .iter()
                        .find(|c| &Self::joint_path(&contexts, c) == path)
                        .map(|c| c.context_id)?;
                    diff.push((context_id, url.clone()));
                }
            }
        }
        if diff.is_empty() {
            None
        } else {
            Some(diff)
        }
    }

    async fn traverse_joint(&mut self, delta: i64) -> Result<bool> {
        self.record_joint_history();
        let target_index = self.joint_index as i64 + delta;
        if target_index < 0
            || target_index as usize >= self.joint_history.len()
        {
            return Ok(false);
        }
        let from = self.joint_history[self.joint_index].clone();
        let target = self.joint_history[target_index as usize].clone();
        let Some(diff) = self.joint_frame_diff(&from, &target) else {
            return Ok(false);
        };
        for (context_id, url) in diff {
            self.beforeunload_allows_context(context_id)?;
            let url_js = serde_json::to_string(&url).unwrap();
            self.eval_protocol_context(
                context_id,
                &format!(
                    "window.location.href = {url_js}; \
                     return {{ok:true, value:null}};"
                ),
            )?;
            self.inner.settle(3_000).await;
        }
        self.joint_index = target_index as usize;
        self.prune_frame_stack();
        Ok(true)
    }

    pub async fn back(&mut self) -> Result<()> {
        self.clear_frame_stack();
        let from_url = self.url();
        if self.traverse_joint(-1).await? {
            self.element_frames.clear();
            self.set_navigation_activation("traverse", &from_url);
            return Ok(());
        }
        self.eval_protocol(
            "try { sessionStorage.setItem('__rapidon_restore_form', '1'); } \
             catch (e) {} history.back(); \
             return {ok:true,value:null};",
        )?;
        self.inner.settle(3_000).await;
        self.element_frames.clear();
        if self.joint_index > 0 {
            self.joint_index -= 1;
            let snapshot = self.joint_snapshot();
            self.joint_history[self.joint_index] = snapshot;
        }
        self.set_navigation_activation("traverse", &from_url);
        Ok(())
    }

    pub async fn forward(&mut self) -> Result<()> {
        self.clear_frame_stack();
        let from_url = self.url();
        if self.traverse_joint(1).await? {
            self.element_frames.clear();
            self.set_navigation_activation("traverse", &from_url);
            return Ok(());
        }
        self.eval_protocol(
            "try { sessionStorage.setItem('__rapidon_restore_form', '1'); } \
             catch (e) {} history.forward(); \
             return {ok:true,value:null};",
        )?;
        self.inner.settle(3_000).await;
        self.element_frames.clear();
        if self.joint_index + 1 < self.joint_history.len() {
            self.joint_index += 1;
            let snapshot = self.joint_snapshot();
            self.joint_history[self.joint_index] = snapshot;
        } else {
            self.record_joint_history();
        }
        self.set_navigation_activation("traverse", &from_url);
        Ok(())
    }

    pub async fn refresh(&mut self) -> Result<()> {
        let url = self.url();
        if url == "about:blank" {
            return Ok(());
        }
        // A reload keeps the history entry's state object.
        let state = self
            .eval_protocol(
                "return {ok:true, value: history.state === undefined \
                   ? null : history.state};",
            )
            .unwrap_or(Value::Null);
        // A reload also restores form-control state.
        let _ = self.eval_protocol(
            "try { sessionStorage.setItem('__rapidon_restore_form', '1'); } \
             catch (e) {} return {ok:true,value:null};",
        );
        self.goto(&url, None, WaitStrategy::Load).await?;
        if !state.is_null() {
            let state_js = serde_json::to_string(&state).unwrap();
            let _ = self.eval_protocol(&format!(
                "try {{ history.replaceState({state_js}, '', location.href); }} \
                 catch (e) {{}} return {{ok:true, value:null}};"
            ));
        }
        self.set_navigation_activation("reload", &url);
        Ok(())
    }

    pub async fn settle(&mut self, max_ms: u64) {
        self.inner.settle(max_ms).await;
    }

    /// One autonomous event-loop turn for a session whose client
    /// is idle: page timers, fetch completions and frame work
    /// progress exactly as in a real browser between commands,
    /// so a `setTimeout(() => alert(...), 100)` opens its dialog
    /// while no command is running (the dialog then freezes this
    /// turn until the alert endpoints resolve it off-thread).
    /// The future parks on the runtime's real timer/network
    /// waker and is cancel-safe: the owner selects it against
    /// incoming commands. Returns true when the page reached
    /// full idle (nothing left until new work is scheduled).
    /// A document navigation queued by the turn (timer assigning
    /// `location`, link activation) is committed here, through
    /// the same beforeunload gate as any navigation.
    pub async fn pump_idle_turn(&mut self) -> bool {
        if !self.inner.has_js() {
            return true;
        }
        let idle = self
            .inner
            .run_autonomous_event_loop_turn()
            .await
            .unwrap_or(true);
        if self.inner.has_pending_navigation() {
            // Canceled (beforeunload dismissed) or failed
            // navigations leave the document in place; the next
            // command observes the real URL either way.
            let _ = self.inner.process_pending_navigation().await;
            self.prune_frame_stack();
            return false;
        }
        idle
    }

    /// Run beforeunload handlers for closing this window
    /// (classic close window / BiDi close promptUnload). True
    /// when the close may proceed; with handler "ignore" this
    /// blocks until the prompt is handled off-thread.
    pub fn run_beforeunload(&mut self) -> bool {
        self.inner.beforeunload_allows_navigation(None)
    }

    /// Fire pagehide on the current document (window close).
    pub fn fire_pagehide(&mut self) {
        self.inner.fire_pagehide("about:blank");
    }

    /// beforeunload for session deletion: handlers run and the
    /// prompt is auto-accepted even under a BiDi "ignore"
    /// handler — deleting the session must never block on a
    /// prompt nobody can handle afterwards. Under "ignore" the
    /// event still fires; only the prompt is skipped.
    pub fn run_beforeunload_auto(&mut self) {
        if self.dialogs.beforeunload_handler() == "ignore" {
            let _ = self
                .inner
                .evaluate("globalThis.__obscura_fireBeforeUnload()");
        } else {
            self.inner.beforeunload_allows_navigation(None);
        }
    }

    /// beforeunload gate for a child browsing context about to
    /// navigate/reload/traverse: fire the frame document's
    /// handlers, then the session handler decides. Err is the
    /// canceled-navigation error BiDi reports as unknown error.
    fn beforeunload_allows_context(&mut self, context_id: u32) -> Result<()> {
        let prompt = self
            .eval_protocol_context(
                context_id,
                "return {ok:true, value: \
                   globalThis.__obscura_fireBeforeUnload() === true};",
            )
            .map(|v| v.as_bool().unwrap_or(false))
            .unwrap_or(false);
        if prompt && !self.dialogs.beforeunload_decision() {
            return Err(EngineError::Navigation(
                "navigation canceled by beforeunload prompt".into(),
            ));
        }
        Ok(())
    }

    /// True after a pageLoadStrategy=none navigation whose
    /// script/subresource phase has not run yet.
    pub fn has_pending_document_finish(&self) -> bool {
        self.inner.has_pending_document_finish()
    }

    // -- state ----------------------------------------------------------

    pub fn url(&mut self) -> String {
        if self.inner.has_js() {
            let v = self.inner.evaluate("window.location.href");
            if let Some(s) = v.as_str() {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
        self.inner.url_string()
    }

    pub fn title(&mut self) -> String {
        if self.inner.has_js() {
            let v = self.inner.evaluate("document.title");
            if let Some(s) = v.as_str() {
                return s.to_string();
            }
        }
        self.inner.title.clone()
    }

    /// Serialized DOM of the *current* frame's document.
    pub fn source(&mut self) -> Result<String> {
        if self.inner.has_js() {
            let value = self.eval_protocol(
                "return {ok:true, value: document.documentElement.outerHTML};",
            )?;
            if let Some(s) = value.as_str() {
                if !s.is_empty() {
                    return Ok(s.to_string());
                }
            }
            return Err(EngineError::Internal(
                "page source unavailable (empty documentElement)".into(),
            ));
        }
        if self.inner.url_string() == "about:blank" {
            return Ok("<html><head></head><body></body></html>".to_string());
        }
        Err(EngineError::Internal(
            "page source unavailable before first navigation".into(),
        ))
    }

    #[cfg(feature = "render")]
    pub async fn screenshot_png(&mut self) -> Result<Vec<u8>> {
        self.inner.prepare_screenshot_resources(1_000).await;
        let viewport = self.inner.viewport;
        self.inner.screenshot(viewport).ok_or_else(|| {
            EngineError::Internal(
                "screenshot failed: engine returned no image (no DOM yet?)".into(),
            )
        })
    }

    /// Screenshot of one child browsing context's own viewport
    /// (BiDi captureScreenshot on a child navigable): the frame
    /// document painted at its owner element's content box, not
    /// the top-level page. A CSS `zoom` on the frame element or
    /// any ancestor (in any ancestor document) scales the raster
    /// like a device pixel ratio, layout staying in child CSS
    /// pixels. Returns (PNG, scale, viewport CSS size).
    #[cfg(feature = "render")]
    pub async fn screenshot_context_png(
        &mut self,
        context_id: u32,
    ) -> Result<(Vec<u8>, f64, (f64, f64))> {
        if context_id == 0 {
            self.inner.prepare_screenshot_resources(1_000).await;
            let viewport = self.inner.viewport;
            let png = self.inner.screenshot(viewport).ok_or_else(|| {
                EngineError::Internal(
                    "screenshot failed: engine returned no image \
                     (no DOM yet?)"
                        .into(),
                )
            })?;
            // Raster scale from the PNG header against the CSS
            // viewport (mobile page scale rasterizes denser).
            let scale = if png.len() >= 24 && viewport.0 > 0.0 {
                let width = u32::from_be_bytes([
                    png[16], png[17], png[18], png[19],
                ]) as f64;
                let scale = width / viewport.0 as f64;
                if scale.is_finite() && scale > 0.0 {
                    scale
                } else {
                    1.0
                }
            } else {
                1.0
            };
            return Ok((
                png,
                scale,
                (viewport.0 as f64, viewport.1 as f64),
            ));
        }
        // Zoom chain, innermost frame outward. A frame element
        // that cannot be found contributes 1 rather than failing
        // the capture; the paint target lookup below is the
        // authority on whether the context can be captured.
        let mut scale = 1.0f64;
        let mut current = Some(context_id);
        let mut hops = 0;
        while let Some(id) = current {
            hops += 1;
            if hops > 32 {
                break;
            }
            let Some(info) = self
                .child_contexts()
                .into_iter()
                .find(|child| child.context_id == id)
            else {
                break;
            };
            if let Some(frame_id) = info.frame_id {
                let body = format!(
                    "var frames = document.querySelectorAll(\
                       'iframe, frame, object, embed'); \
                     var el = null; \
                     for (var i = 0; i < frames.length; i++) {{ \
                       if (frames[i]._frameId === {frame_id}) \
                         {{ el = frames[i]; break; }} \
                     }} \
                     if (!el) return {{ok:true, value:1}}; \
                     var zoom = 1; \
                     for (var node = el; node; \
                          node = node.parentElement) {{ \
                       var raw = ''; \
                       try {{ raw = getComputedStyle(node).zoom \
                         || ''; }} catch (e) {{}} \
                       var parsed = parseFloat(raw); \
                       if (isFinite(parsed) && parsed > 0) {{ \
                         if (String(raw).indexOf('%') >= 0) \
                           parsed /= 100; \
                         zoom *= parsed; \
                       }} \
                     }} \
                     return {{ok:true, value:zoom}};"
                );
                if let Ok(value) =
                    self.eval_protocol_context(info.parent_context_id, &body)
                {
                    if let Some(zoom) = value.as_f64() {
                        if zoom.is_finite() && zoom > 0.0 {
                            scale *= zoom;
                        }
                    }
                }
            }
            current = if info.parent_context_id == 0 {
                None
            } else {
                Some(info.parent_context_id)
            };
        }
        if !scale.is_finite() || scale <= 0.0 {
            scale = 1.0;
        }
        scale = scale.clamp(0.05, 16.0);
        self.inner.prepare_screenshot_resources(1_000).await;
        let (png, viewport) = self
            .inner
            .screenshot_context(context_id, scale as f32)
            .ok_or_else(|| {
                EngineError::UnableToCaptureScreen(format!(
                    "browsing context {context_id} has no capturable \
                     viewport (frame removed or zero-sized box)"
                ))
            })?;
        Ok((png, scale, (viewport.0 as f64, viewport.1 as f64)))
    }

    #[cfg(not(feature = "render"))]
    pub async fn screenshot_context_png(
        &mut self,
        _context_id: u32,
    ) -> Result<(Vec<u8>, f64, (f64, f64))> {
        Err(EngineError::Unsupported(
            "screenshot requires a rapidon-driver build with the render \
             feature; this binary was built without it for size"
                .into(),
        ))
    }

    /// No-render build: screenshot is honestly unsupported (the
    /// rasterizer is compiled out to save ~35 MB). Everything else —
    /// navigation, DOM, JS, capture, cookies — is unaffected.
    #[cfg(not(feature = "render"))]
    pub async fn screenshot_png(&mut self) -> Result<Vec<u8>> {
        Err(EngineError::Unsupported(
            "screenshot requires a rapidon-driver build with the render \
             feature; this binary was built without it for size"
                .into(),
        ))
    }

    /// Element screenshot: scroll the element into view, then rasterize
    /// its document-space rectangle with the engine's region capture.
    /// Inside a frame, the frame elements' offsets are accumulated so
    /// the region addresses the top document.
    ///
    /// The scroll follows the WebDriver "scroll into view" algorithm
    /// (block:end, inline:nearest, only when not already in view).
    /// block:center clamped against a scroll container's maximum
    /// offset and left the target clipped by the container's edge
    /// (WPT take_element_screenshot/scroll_into_view); end alignment
    /// puts the whole element inside the container. behavior:instant
    /// keeps a CSS scroll-behavior:smooth container from animating
    /// past the capture.
    #[cfg(feature = "render")]
    pub async fn element_screenshot_png(&mut self, id: &str) -> Result<Vec<u8>> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            "if (el.scrollIntoView) { try { \
               var vr = el.getBoundingClientRect(); \
               var inView = vr.width > 0 && vr.height > 0 && \
                 vr.top >= 0 && vr.left >= 0 && \
                 vr.bottom <= window.innerHeight && \
                 vr.right <= window.innerWidth; \
               if (!inView) el.scrollIntoView({block:'end', inline:'nearest', behavior:'instant'}); \
             } catch(e){} } \
             var r = __rapidon_rect(el); \
             return {ok:true, value:{x:r.x + window.scrollX, \
               y:r.y + window.scrollY, width:r.width, height:r.height, \
               scrollX:window.scrollX, scrollY:window.scrollY, \
               vw:window.innerWidth, vh:window.innerHeight}};",
        );
        let mut rect = self.eval_protocol(&body)?;
        // Accumulate iframe offsets from the innermost frame outward.
        for depth in (0..self.frame_stack.len()).rev() {
            let frame_id = self.frame_stack[depth];
            let parent = if depth == 0 {
                None
            } else {
                Some(self.frame_stack[depth - 1])
            };
            let offset_body = format!(
                "var frames = document.querySelectorAll('iframe, frame'); \
                 for (var i = 0; i < frames.length; i++) {{ \
                   if (frames[i]._frameId === {frame_id}) {{ \
                     var r = frames[i].getBoundingClientRect(); \
                     return {{ok:true, value:{{x:r.left + window.scrollX, \
                       y:r.top + window.scrollY}}}}; \
                   }} \
                 }} \
                 return {{ok:false, error:'no such frame', \
                          message:'frame element not found in parent document'}};"
            );
            let offset = self.eval_protocol_in(parent, &offset_body)?;
            rect["x"] = json!(rect["x"].as_f64().unwrap_or(0.0)
                + offset["x"].as_f64().unwrap_or(0.0));
            rect["y"] = json!(rect["y"].as_f64().unwrap_or(0.0)
                + offset["y"].as_f64().unwrap_or(0.0));
        }
        let (mut x, mut y, mut width, mut height) = (
            rect["x"].as_f64().unwrap_or(0.0) as f32,
            rect["y"].as_f64().unwrap_or(0.0) as f32,
            rect["width"].as_f64().unwrap_or(0.0) as f32,
            rect["height"].as_f64().unwrap_or(0.0) as f32,
        );
        if width <= 0.0 || height <= 0.0 {
            return Err(EngineError::UnableToCaptureScreen(format!(
                "element {id} has no visible box ({width}x{height}) to screenshot"
            )));
        }
        // An element larger than the viewport is captured as
        // its visible intersection with the viewport, not
        // rasterized whole (a 32768px element would otherwise
        // exhaust the raster allocation limit).
        if self.frame_stack.is_empty() {
            let (sx, sy, vw, vh) = (
                rect["scrollX"].as_f64().unwrap_or(0.0) as f32,
                rect["scrollY"].as_f64().unwrap_or(0.0) as f32,
                rect["vw"].as_f64().unwrap_or(0.0) as f32,
                rect["vh"].as_f64().unwrap_or(0.0) as f32,
            );
            if vw > 0.0 && vh > 0.0 {
                let right = (x + width).min(sx + vw);
                let bottom = (y + height).min(sy + vh);
                x = x.max(sx);
                y = y.max(sy);
                width = right - x;
                height = bottom - y;
                if width <= 0.0 || height <= 0.0 {
                    return Err(EngineError::UnableToCaptureScreen(format!(
                        "element {id} is outside the viewport"
                    )));
                }
            }
        }
        self.inner.prepare_screenshot_resources(1_000).await;
        self.inner
            .screenshot_region(obscura_browser::CaptureRegion::new(
                x, y, width, height, 1.0,
            ))
            .map_err(|e| {
                EngineError::UnableToCaptureScreen(format!(
                    "element screenshot failed: {e:?}"
                ))
            })
    }

    #[cfg(not(feature = "render"))]
    pub async fn element_screenshot_png(&mut self, _id: &str) -> Result<Vec<u8>> {
        Err(EngineError::Unsupported(
            "element screenshot requires a rapidon-driver build with the \
             render feature; this binary was built without it for size"
                .into(),
        ))
    }

    /// Print to PDF (W3C `POST /print`). The engine exporter is
    /// raster-backed over the print-media layout: real paginated PDF,
    /// but no CSS paged-media headers/footers (declared limit).
    #[cfg(feature = "render")]
    pub async fn print_pdf(&mut self, options: &PrintOptions) -> Result<Vec<u8>> {
        self.inner.prepare_screenshot_resources(1_000).await;
        let raster = obscura_browser::RasterPdfOptions {
            landscape: options.landscape,
            print_background: options.background,
            scale: options.scale,
            page_ranges: options
                .page_ranges
                .iter()
                .map(|(start, end)| obscura_browser::RasterPdfPageRange {
                    start: *start,
                    end: *end,
                })
                .collect(),
            paper_width_in: options.page_width_cm / 2.54,
            paper_height_in: options.page_height_cm / 2.54,
            margin_top_in: options.margin_top_cm / 2.54,
            margin_bottom_in: options.margin_bottom_cm / 2.54,
            margin_left_in: options.margin_left_cm / 2.54,
            margin_right_in: options.margin_right_cm / 2.54,
            header_template: options.header_template.clone(),
            footer_template: options.footer_template.clone(),
            display_header_footer: options.display_header_footer
                || options.header_template.is_some()
                || options.footer_template.is_some(),
            shrink_to_fit: options.shrink_to_fit,
            document_title: self.title(),
            document_url: self.url(),
        };
        self.inner
            .raster_pdf(raster)
            .map_err(|e| EngineError::Internal(format!("print to PDF failed: {e}")))
    }

    #[cfg(not(feature = "render"))]
    pub async fn print_pdf(&mut self, _options: &PrintOptions) -> Result<Vec<u8>> {
        Err(EngineError::Unsupported(
            "print to PDF requires a rapidon-driver build with the render \
             feature; this binary was built without it for size"
                .into(),
        ))
    }

    // -- JS evaluation --------------------------------------------------

    /// Run JS statements that `return` a protocol object
    /// `{ok:true,value}` / `{ok:false,error,message}` and map it to a
    /// Rust result. This is the single funnel for all DOM operations,
    /// so stale/invalid-selector/javascript errors stay distinct.
    /// Frame id of the current browsing context (`None` = top).
    pub fn current_frame(&self) -> Option<u32> {
        self.frame_stack.last().copied()
    }

    /// Live child browsing contexts of this page, in creation
    /// order. This is the surface WebDriver BiDi's getTree,
    /// contextCreated/Destroyed and per-context realms are built
    /// on; ids are stable across frame navigations.
    pub fn child_contexts(&mut self) -> Vec<FrameContextInfo> {
        self.inner
            .child_contexts()
            .into_iter()
            .map(|context| FrameContextInfo {
                context_id: context.context_id,
                parent_context_id: context.parent_context_id,
                frame_id: context.frame_id,
                name: context.name,
                url: context.url,
                planned_navigation: context.planned_navigation,
                planned_url: context.planned_url,
            })
            .collect()
    }

    /// Browsing-context id of the classic current frame
    /// (0 = top-level).
    pub fn current_frame_context_id(&mut self) -> Option<u32> {
        match self.current_frame() {
            None => Some(0),
            Some(frame_id) => self
                .child_contexts()
                .into_iter()
                .find(|context| context.frame_id == Some(frame_id))
                .map(|context| context.context_id),
        }
    }

    /// Resolve a browsing-context id to the realm frame id to
    /// evaluate in (`None` = top document). An unknown or
    /// removed context, and a context with no document realm
    /// (an HTML object/embed whose load the engine does not
    /// drive), are `no such frame` with the reason named.
    fn frame_for_context(&mut self, context_id: u32) -> Result<Option<u32>> {
        if context_id == 0 {
            return Ok(None);
        }
        match self
            .child_contexts()
            .into_iter()
            .find(|context| context.context_id == context_id)
        {
            Some(context) => match context.frame_id {
                Some(frame_id) => Ok(Some(frame_id)),
                None => Err(EngineError::NoSuchFrame(format!(
                    "browsing context {context_id} has no document \
                     realm (its document has not loaded)"
                ))),
            },
            None => Err(EngineError::NoSuchFrame(format!(
                "no such frame: browsing context {context_id} is \
                 not attached to this page"
            ))),
        }
    }

    /// Evaluate a protocol body in a browsing context by id,
    /// without disturbing the classic current-frame stack.
    fn eval_protocol_context(
        &mut self,
        context_id: u32,
        body: &str,
    ) -> Result<Value> {
        let frame = self.frame_for_context(context_id)?;
        self.eval_protocol_in(frame, body)
    }

    /// Navigate a child browsing context to `url` (BiDi
    /// browsingContext.navigate on a frame). The navigation runs
    /// in the frame's own realm, so cross-origin frames navigate
    /// exactly as a driver may navigate them.
    pub async fn navigate_context(
        &mut self,
        context_id: u32,
        url: &str,
    ) -> Result<String> {
        if context_id == 0 {
            return Err(EngineError::InvalidArgument(
                "navigate_context addresses child contexts; use goto \
                 for the top-level document"
                    .into(),
            ));
        }
        self.beforeunload_allows_context(context_id)?;
        let url_js = serde_json::to_string(url).unwrap();
        self.eval_protocol_context(
            context_id,
            &format!(
                "window.location.href = {url_js}; \
                 return {{ok:true, value:null}};"
            ),
        )?;
        self.inner.settle(3_000).await;
        self.prune_frame_stack();
        match self
            .child_contexts()
            .into_iter()
            .find(|context| context.context_id == context_id)
        {
            Some(context) => Ok(context.url),
            None => Err(EngineError::NoSuchFrame(format!(
                "browsing context {context_id} was removed during \
                 navigation"
            ))),
        }
    }

    /// Reload a child browsing context's document.
    pub async fn reload_context(&mut self, context_id: u32) -> Result<String> {
        self.beforeunload_allows_context(context_id)?;
        self.eval_protocol_context(
            context_id,
            "window.location.reload(); return {ok:true, value:null};",
        )?;
        self.inner.settle(3_000).await;
        self.prune_frame_stack();
        Ok(self
            .child_contexts()
            .into_iter()
            .find(|context| context.context_id == context_id)
            .map(|context| context.url)
            .unwrap_or_else(|| "about:blank".to_string()))
    }

    /// Traverse a child browsing context's session history.
    pub async fn traverse_context(
        &mut self,
        context_id: u32,
        delta: i64,
    ) -> Result<()> {
        self.beforeunload_allows_context(context_id)?;
        self.eval_protocol_context(
            context_id,
            &format!(
                "window.history.go({delta}); \
                 return {{ok:true, value:null}};"
            ),
        )?;
        self.inner.settle(3_000).await;
        self.prune_frame_stack();
        Ok(())
    }

    fn eval_protocol(&mut self, body: &str) -> Result<Value> {
        self.refresh_frame_stack();
        self.eval_protocol_in(self.current_frame(), body)
    }

    /// Evaluate a protocol body in a specific frame realm (`None` =
    /// top document). Element/shadow references returned anywhere in
    /// the value are recorded as belonging to that frame.
    fn eval_protocol_in(&mut self, frame: Option<u32>, body: &str) -> Result<Value> {
        // Driver-internal evaluation runs with pristine intrinsics
        // swapped in (see PRELOAD_JS): page replacements of
        // built-ins must neither break nor observe protocol code.
        // The client's own script swaps the page's values back in
        // around itself (execute_sync_frame/execute_async_frame).
        // If the watchdog terminates V8 mid-script the finally may
        // not run; the next protocol evaluation's swap-out then
        // restores the page's values, so the state self-heals.
        let script = format!(
            "(function(){{ var __swap = window.__rapidon_swap_intrinsics; \
             if (__swap) __swap(true); \
             try {{ window.__rapidon_next = Math.max(window.__rapidon_next || 0, {}); \
             {JS_PRELUDE} \
             try {{ var __out = (function(){{ {body} }})(); \
                    return {{out: __out, next: window.__rapidon_next || 0}}; }} \
             catch (e) {{ return {{out: {{ok:false, \
                    error: (e && e.__rapidon_stale) ? 'stale' \
                      : ((e && e.__rapidon_error) || 'javascript'), \
                    message: String((e && e.stack) || e)}}, \
                    next: window.__rapidon_next || 0}}; }} }} \
             finally {{ if (__swap) __swap(false); }} }})()",
            self.next_element
        );
        let armed = self.eval_watchdog.and_then(|budget| {
            self.inner
                .isolate_handle()
                .map(|handle| obscura_js::cdp_watchdog::arm(handle, budget))
        });
        // NOTE: no `?` inside this match — the watchdog must be
        // disarmed (and a fired termination cleared) on *every*
        // path, including evaluation errors. An early return here
        // once left the isolate terminating forever: every later
        // script failed with "execution terminated".
        let raw_result: Result<Value> = match frame {
            None => {
                if self.inner.has_js() {
                    self.inner
                        .evaluate_script(&script)
                        .map_err(EngineError::JavaScript)
                } else {
                    Ok(self.inner.evaluate(&script))
                }
            }
            Some(frame_id) => self
                .inner
                .evaluate_in_frame_id(frame_id, &script)
                .map_err(|error| {
                    if error.starts_with("no such frame") {
                        EngineError::NoSuchFrame(format!(
                            "frame {frame_id} is no longer attached"
                        ))
                    } else {
                        EngineError::JavaScript(error)
                    }
                }),
        };
        if let Some(armed) = armed {
            if obscura_js::cdp_watchdog::disarm(armed) {
                // Watchdog fired: V8 was terminated mid-script. Clear
                // the termination flag so the isolate/session stays
                // usable, and report the W3C script timeout.
                self.inner.cancel_v8_termination();
                let budget = self.eval_watchdog.unwrap_or_default();
                return Err(EngineError::ScriptTimeout(format!(
                    "script did not finish within {}ms and was \
                     terminated; the session remains usable",
                    budget.as_millis()
                )));
            }
        }
        let raw = raw_result?;
        if let Some(next) = raw.get("next").and_then(|v| v.as_f64()) {
            if next >= 0.0 {
                self.next_element = self.next_element.max(next as u64);
            }
        }
        let out = raw.get("out").cloned().ok_or_else(|| {
            EngineError::JavaScript(
                "script evaluation returned no result (page may have no JS runtime yet; navigate first)"
                    .into(),
            )
        })?;
        if out.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            let value = out.get("value").cloned().unwrap_or(Value::Null);
            self.record_element_frames(&value, frame);
            return Ok(value);
        }
        let kind = out.get("error").and_then(|v| v.as_str()).unwrap_or("javascript");
        let message = out
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown JavaScript error")
            .to_string();
        Err(match kind {
            "stale" => EngineError::StaleElement(message),
            "no such element" => EngineError::NoSuchElement(message),
            "invalid selector" => EngineError::InvalidSelector(message),
            "invalid argument" => EngineError::InvalidArgument(message),
            "not interactable" => EngineError::NotInteractable(message),
            "invalid element state" => EngineError::InvalidElementState(message),
            "unsupported" => EngineError::Unsupported(message),
            "no such frame" => EngineError::NoSuchFrame(message),
            "no such window" => EngineError::NoSuchWindow(message),
            "no such alert" => EngineError::NoSuchAlert(message),
            "no such shadow root" => EngineError::NoSuchShadowRoot(message),
            "move target out of bounds" => {
                EngineError::MoveTargetOutOfBounds(message)
            }
            _ => EngineError::JavaScript(message),
        })
    }

    fn record_element_frames(&mut self, value: &Value, frame: Option<u32>) {
        match value {
            Value::Object(map) => {
                if map.len() == 1 {
                    if let Some(id) = map.get(ELEMENT_KEY).and_then(|v| v.as_str()) {
                        self.element_frames.insert(id.to_string(), frame);
                        return;
                    }
                }
                for item in map.values() {
                    self.record_element_frames(item, frame);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.record_element_frames(item, frame);
                }
            }
            _ => {}
        }
    }

    /// W3C: an element reference belongs to the frame it was found
    /// in; using it from another frame is a stale reference.
    fn check_element_frame(&self, id: &str) -> Result<()> {
        if let Some(owner) = self.element_frames.get(id) {
            if *owner != self.current_frame() {
                return Err(EngineError::StaleElement(format!(
                    "element {id} belongs to a different frame; switch to \
                     that frame before using it"
                )));
            }
        }
        Ok(())
    }

    /// After a command that may have navigated the top document,
    /// drop a frame stack whose frames no longer exist.
    fn clear_frame_stack(&mut self) {
        self.frame_stack.clear();
        self.frame_context_stack.clear();
    }

    /// Record the browsing context behind each frame-stack entry.
    fn sync_frame_context_stack(&mut self) {
        let contexts = self.child_contexts();
        self.frame_context_stack = self
            .frame_stack
            .iter()
            .map(|frame_id| {
                contexts
                    .iter()
                    .find(|context| context.frame_id == Some(*frame_id))
                    .map(|context| context.context_id)
                    .unwrap_or(0)
            })
            .collect();
    }

    /// Follow each stacked browsing context to its current realm.
    /// A context that no longer exists drops the whole stack to
    /// the top document (the frame was removed); a context whose
    /// document is mid-replacement keeps its last realm id until
    /// the new one appears, so implicit-wait retries can land.
    fn refresh_frame_stack(&mut self) {
        if self.frame_context_stack.is_empty()
            || self.frame_context_stack.len() != self.frame_stack.len()
            || self.frame_context_stack.contains(&0)
        {
            return;
        }
        let contexts = self.child_contexts();
        let mut refreshed = Vec::with_capacity(self.frame_stack.len());
        for (index, context_id) in self.frame_context_stack.iter().enumerate() {
            match contexts
                .iter()
                .find(|context| context.context_id == *context_id)
            {
                Some(context) => refreshed
                    .push(context.frame_id.unwrap_or(self.frame_stack[index])),
                None => {
                    self.clear_frame_stack();
                    return;
                }
            }
        }
        self.frame_stack = refreshed;
    }

    fn prune_frame_stack(&mut self) {
        self.refresh_frame_stack();
        if self.frame_stack.is_empty() {
            return;
        }
        let alive = self
            .frame_stack
            .iter()
            .all(|id| self.inner.frames.iter().any(|f| f.frame_id() == *id));
        if !alive {
            self.clear_frame_stack();
        }
    }

    /// Convert W3C script arguments to a JS array expression, turning
    /// element references back into live elements.
    fn args_to_js(args: &Value) -> Result<String> {
        fn convert(v: &Value) -> Result<String> {
            match v {
                Value::Object(map) => {
                    if map.len() == 1 {
                        if let Some(id) = map.get(ELEMENT_KEY).and_then(|x| x.as_str()) {
                            return Ok(format!(
                                "__rapidon_get({})",
                                serde_json::to_string(id).unwrap()
                            ));
                        }
                        if let Some(id) = map.get(SHADOW_KEY).and_then(|x| x.as_str()) {
                            return Ok(format!(
                                "__rapidon_get_shadow({})",
                                serde_json::to_string(id).unwrap()
                            ));
                        }
                        if let Some(context) =
                            map.get("__rapidon_window_context").and_then(|x| x.as_u64())
                        {
                            return Ok(format!(
                                "(window.__obscura_windowForContext \
                                   ? window.__obscura_windowForContext({context}) \
                                   : window)"
                            ));
                        }
                        if let Some(id) = map
                            .get("__rapidon_window_proxy")
                            .and_then(|x| x.as_str())
                        {
                            let id_js = serde_json::to_string(id).unwrap();
                            return Ok(format!(
                                "((window.__rapidon_proxies || {{}})[{id_js}] || \
                                  (window.__rapidon_make_proxy \
                                     ? window.__rapidon_make_proxy({id_js}, \
                                         'about:blank', '') \
                                     : null))"
                            ));
                        }
                    }
                    let mut parts = Vec::new();
                    for (k, val) in map {
                        parts.push(format!(
                            "{}:{}",
                            serde_json::to_string(k).unwrap(),
                            convert(val)?
                        ));
                    }
                    Ok(format!("{{{}}}", parts.join(",")))
                }
                Value::Array(items) => {
                    let parts: Result<Vec<String>> = items.iter().map(convert).collect();
                    Ok(format!("[{}]", parts?.join(",")))
                }
                other => Ok(serde_json::to_string(other).unwrap()),
            }
        }
        match args {
            Value::Array(items) => {
                let parts: Result<Vec<String>> = items.iter().map(convert).collect();
                Ok(format!("[{}]", parts?.join(",")))
            }
            Value::Null => Ok("[]".to_string()),
            _ => Err(EngineError::InvalidArgument(
                "script args must be an array".into(),
            )),
        }
    }

    /// W3C execute/sync. The script body may use `return` and
    /// `arguments`. Element arguments and element return values are
    /// converted. A returned Promise is **not** awaited (per spec);
    /// use execute_async for that.
    pub async fn execute_sync(&mut self, script: &str, args: &Value) -> Result<Value> {
        self.execute_sync_with_timeout(script, args, Duration::from_secs(30))
            .await
    }

    /// `execute_sync` bounded by the W3C script timeout: runaway
    /// user JS (`while(true){}`, catastrophic regex) is terminated
    /// by the V8 watchdog and reported as `script timeout` instead
    /// of wedging the session thread (and every queued command
    /// behind it) forever.
    pub async fn execute_sync_with_timeout(
        &mut self,
        script: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.execute_sync_frame(None, script, args, timeout).await
    }

    /// `execute_sync_with_timeout` in a browsing context by id
    /// (0 = top-level), leaving the classic current frame alone.
    pub async fn execute_sync_in_context(
        &mut self,
        context_id: u32,
        script: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        let frame = self.frame_for_context(context_id)?;
        self.execute_sync_frame(Some(frame), script, args, timeout)
            .await
    }

    async fn execute_sync_frame(
        &mut self,
        frame_override: Option<Option<u32>>,
        script: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        let args_js = Self::args_to_js(args)?;
        // The client's script runs with the page's own built-ins
        // (it is page-realm code); argument conversion before it
        // and result wrapping after it are driver code and run
        // with pristine intrinsics (eval_protocol_in swapped them
        // in; swap the page's back in only around the script).
        let body = format!(
            "var __args = {args_js}; \
             var __swap = window.__rapidon_swap_intrinsics; \
             if (__swap) __swap(false); \
             var __r; \
             try {{ __r = (function(){{ {script} \n}}).apply(null, __args); }} \
             finally {{ if (__swap) __swap(true); }} \
             return {{ok:true, value: __rapidon_wrap(__r)}};"
        );
        self.eval_watchdog = Some(timeout);
        let result = match frame_override {
            Some(frame) => self.eval_protocol_in(frame, &body),
            None => self.eval_protocol(&body),
        };
        self.eval_watchdog = None;
        let value = result?;
        if self.inner.has_pending_navigation() {
            self.inner.settle(3_000).await;
        }
        Ok(value)
    }

    /// W3C execute/async: the script receives a callback as its last
    /// argument; we poll (pumping the event loop via settle) until it
    /// fires or `timeout` elapses. A user prompt opened while it
    /// runs aborts it (success, `null`): the driver already answered
    /// the command when the prompt appeared, and polling on to the
    /// script timeout would wedge the session thread behind a
    /// dialog the client is handling through the alert endpoints.
    pub async fn execute_async(
        &mut self,
        script: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.execute_async_frame(None, script, args, timeout).await
    }

    /// `execute_async` in a browsing context by id.
    pub async fn execute_async_in_context(
        &mut self,
        context_id: u32,
        script: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        let frame = self.frame_for_context(context_id)?;
        self.execute_async_frame(Some(frame), script, args, timeout)
            .await
    }

    async fn execute_async_frame(
        &mut self,
        frame_override: Option<Option<u32>>,
        script: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        let dialogs_before = self.dialogs.opened_count();
        let args_js = Self::args_to_js(args)?;
        self.async_counter += 1;
        let token = format!("async-{}", self.async_counter);
        let token_js = serde_json::to_string(&token).unwrap();
        // As execute_sync_frame: the client's script sees the
        // page's built-ins; the callback's result wrapping is
        // driver code and swaps pristine intrinsics in (the
        // callback may fire later, from a page timer, when the
        // page's values are active again).
        let body = format!(
            "window.__rapidon_async = window.__rapidon_async || {{}}; \
             window.__rapidon_async[{token_js}] = {{done:false}}; \
             var __cb = function(v){{ \
               var __swap = window.__rapidon_swap_intrinsics; \
               if (__swap) __swap(true); \
               try {{ window.__rapidon_async[{token_js}] = \
                 {{done:true, value: __rapidon_wrap(v)}}; }} \
               finally {{ if (__swap) __swap(false); }} }}; \
             var __args = {args_js}; __args.push(__cb); \
             var __swap = window.__rapidon_swap_intrinsics; \
             if (__swap) __swap(false); \
             try {{ (function(){{ {script} \n}}).apply(null, __args); }} \
             finally {{ if (__swap) __swap(true); }} \
             return {{ok:true, value:null}};"
        );
        self.eval_watchdog = Some(timeout);
        let initial = match frame_override {
            Some(frame) => self.eval_protocol_in(frame, &body),
            None => self.eval_protocol(&body),
        };
        self.eval_watchdog = None;
        initial?;
        if self.dialogs.opened_count() != dialogs_before {
            return Ok(Value::Null);
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            // Check before settling: a script that resolves and
            // then navigates (window.location.href = ...; resolve())
            // has its result in the old document, which the first
            // settle would replace before we ever read it.
            let check = format!(
                "var __s = (window.__rapidon_async || {{}})[{token_js}]; \
                 if (!__s) return {{ok:false, error:'javascript', \
                   message:'async script callback lost (page navigated?)'}}; \
                 if (__s.done) {{ delete window.__rapidon_async[{token_js}]; \
                   return {{ok:true, value: __s.value}}; }} \
                 return {{ok:true, value: {{__rapidon_pending:true}}}};"
            );
            let value = match frame_override {
                Some(frame) => self.eval_protocol_in(frame, &check)?,
                None => self.eval_protocol(&check)?,
            };
            let pending = value
                .get("__rapidon_pending")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !pending {
                // The script may have started a navigation before
                // resolving; settle it (as execute_sync does) so
                // the next command observes the new document, not
                // a pending navigation nobody pumps.
                if self.inner.has_pending_navigation() {
                    self.inner.settle(3_000).await;
                    self.prune_frame_stack();
                }
                return Ok(value);
            }
            if std::time::Instant::now() >= deadline {
                return Err(EngineError::ScriptTimeout(format!(
                    "async script did not call its callback within {}ms",
                    timeout.as_millis()
                )));
            }
            self.inner.settle(100).await;
            if self.dialogs.opened_count() != dialogs_before {
                return Ok(Value::Null);
            }
        }
    }

    // -- element location ---------------------------------------------
    //
    // Strategies (W3C `using` values, plus the Selenium conveniences
    // id/name/class name that the Python SDK sends):
    //   css selector      querySelectorAll; invalid CSS -> invalid selector
    //   xpath             document.evaluate snapshot, element nodes only
    //   id / name         DOM traversal comparing id / name attribute
    //   class name        getElementsByClassName; compound (space) rejected
    //   tag name          getElementsByTagName (case-insensitive)
    //   link text         anchors whose normalized text equals the value
    //   partial link text anchors whose normalized text contains the value
    // Scope is the current frame's document, one element's
    // descendants, or an open shadow root's descendants.

    pub fn find_elements(
        &mut self,
        using: &str,
        value: &str,
        scope: &FindScope,
    ) -> Result<Vec<String>> {
        if let FindScope::Element(id) = scope {
            self.check_element_frame(id)?;
        }
        let v = serde_json::to_string(value).unwrap();
        let root = match scope {
            FindScope::Element(id) => format!(
                "__rapidon_get({})",
                serde_json::to_string(id).unwrap()
            ),
            FindScope::Shadow(id) => format!(
                "__rapidon_get_shadow({})",
                serde_json::to_string(id).unwrap()
            ),
            FindScope::Document => "document".to_string(),
        };
        if using == "css selector" {
            validate_css_selector(value)?;
        }
        let collect = match using {
            "css selector" => format!(
                "__els = Array.prototype.slice.call(__root.querySelectorAll({v}));"
            ),
            "xpath" => format!(
                "var __res = document.evaluate({v}, __root, null, \
                   XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null); \
                 for (var i = 0; i < __res.snapshotLength; i++) {{ \
                   var __n = __res.snapshotItem(i); \
                   if (__n && __n.nodeType === 1) __els.push(__n); }}"
            ),
            "id" => format!(
                "var __all = __root.querySelectorAll('*'); \
                 for (var i = 0; i < __all.length; i++) \
                   if (__all[i].id === {v}) __els.push(__all[i]);"
            ),
            "name" => format!(
                "var __all = __root.querySelectorAll('*'); \
                 for (var i = 0; i < __all.length; i++) \
                   if (__all[i].getAttribute && \
                       __all[i].getAttribute('name') === {v}) __els.push(__all[i]);"
            ),
            "class name" => {
                if value.split_whitespace().count() != 1 {
                    return Err(EngineError::InvalidArgument(
                        "compound class names not permitted".into(),
                    ));
                }
                format!(
                    "var __all = __root.querySelectorAll('*'); \
                     for (var i = 0; i < __all.length; i++) \
                       if (__all[i].classList && \
                           __all[i].classList.contains({v})) __els.push(__all[i]);"
                )
            }
            "tag name" => format!(
                "var __all = __root.querySelectorAll('*'); \
                 for (var i = 0; i < __all.length; i++) \
                   if (String(__all[i].tagName).toLowerCase() === \
                       {v}.toLowerCase()) __els.push(__all[i]);"
            ),
            "link text" | "partial link text" => {
                let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
                let nv = serde_json::to_string(&normalized).unwrap();
                let cmp = if using == "link text" {
                    format!("__rapidon_text(__a[i]) === {nv}")
                } else {
                    format!("__rapidon_text(__a[i]).indexOf({nv}) !== -1")
                };
                format!(
                    "var __a = __root.querySelectorAll('a'); \
                     for (var i = 0; i < __a.length; i++) \
                       if ({cmp}) __els.push(__a[i]);"
                )
            }
            other => {
                return Err(EngineError::InvalidArgument(format!(
                    "unsupported locator strategy {other:?}; supported: css selector, \
                     xpath, id, name, class name, tag name, link text, \
                     partial link text"
                )))
            }
        };
        let body = format!(
            "var __root = {root}; var __els = []; \
             try {{ {collect} }} \
             catch (e) {{ if (e && e.__rapidon_stale) throw e; \
               return {{ok:false, error:'invalid selector', \
                        message: String((e && e.message) || e)}}; }} \
             return {{ok:true, value: __els.map(function(el){{ \
                        return __rapidon_reg(el); }})}};"
        );
        let value = self.eval_protocol(&body)?;
        let ids: Vec<String> = value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| i.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let frame = self.current_frame();
        for id in &ids {
            self.element_frames.insert(id.clone(), frame);
        }
        Ok(ids)
    }

    /// Shadow root of an element, as a shadow reference id.
    /// WebDriver names closed roots too (the driver is
    /// privileged where page script is not); an element with no
    /// shadow root at all reports `no such shadow root`.
    pub fn shadow_root(&mut self, element_id: &str) -> Result<String> {
        self.check_element_frame(element_id)?;
        let body = Self::element_body(
            element_id,
            "var root = el.shadowRoot || (window.__obscura_shadowRootForHost ? window.__obscura_shadowRootForHost(el) : null);              if (!root) return {ok:false, error:'no such shadow root',                message:'element has no shadow root'};              return {ok:true, value: __rapidon_reg_shadow(root)};",
        );
        let value = self.eval_protocol(&body)?;
        value
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| EngineError::Internal("shadow root id missing".into()))
    }

    pub fn active_element(&mut self) -> Result<String> {
        let value = self.eval_protocol(
            "var el = document.activeElement || document.body; \
             if (!el) return {ok:false, error:'no such element', \
                              message:'no active element'}; \
             return {ok:true, value: __rapidon_reg(el)};",
        )?;
        let id = value
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| EngineError::Internal("active element id missing".into()))?;
        let frame = self.current_frame();
        self.element_frames.insert(id.clone(), frame);
        Ok(id)
    }

    // -- element operations -------------------------------------------

    fn element_body(id: &str, rest: &str) -> String {
        format!(
            "var el = __rapidon_get({}); {rest}",
            serde_json::to_string(id).unwrap()
        )
    }

    /// DOM-level click, then settle so form submissions, SPA fetches
    /// and click-triggered navigations complete before the next
    /// command observes the page.
    /// Deliver a notificationclick into the active service
    /// worker scope (round 6b, N5). Headless has no OS
    /// notification UI to click, so automation delivers the
    /// click programmatically: the stored notification record
    /// (by tag, or the most recent) is dispatched as a real
    /// ExtendableEvent with `notification` and `action`,
    /// waitUntil is awaited, and the notification is closed.
    /// Returns the dispatch result object; an unknown tag/action
    /// or missing worker is an error, never a fake success.
    pub async fn dispatch_notification_click(
        &mut self,
        tag: Option<&str>,
        action: Option<&str>,
    ) -> Result<Value> {
        let payload = serde_json::json!({
            "tag": tag.unwrap_or_default(),
            "action": action.unwrap_or_default(),
        });
        let script = format!(
            "var cb = arguments[arguments.length - 1]; \
             if (typeof globalThis.__obscura_sw_dispatch !== 'function') \
               {{ cb({{error: 'service workers unavailable'}}); return; }} \
             globalThis.__obscura_sw_dispatch('notificationclick', '', \
               location.origin, {payload}) \
               .then(function(r) {{ cb(r); }}, \
                     function(e) {{ cb({{error: String(e && e.message || e)}}); }});"
        );
        let value = self
            .execute_async(
                &script,
                &serde_json::json!([]),
                Duration::from_secs(10),
            )
            .await?;
        if let Some(error) =
            value.get("error").and_then(|v| v.as_str())
        {
            return Err(EngineError::JavaScript(error.to_string()));
        }
        Ok(value)
    }

    pub async fn element_click(&mut self, id: &str) -> Result<()> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            "if (el.disabled) return {ok:false, error:'not interactable', \
               message:'element is disabled'}; \
             var __select = el.tagName === 'OPTION' && el.closest \
               ? el.closest('select') : null; \
             if (__select && __select.disabled) \
               return {ok:false, error:'not interactable', \
                 message:'element is disabled'}; \
             if (!__rapidon_displayed(el)) \
               return {ok:false, error:'not interactable', \
                 message:'element is not displayed'}; \
             if (__select) { \
               if (__select.focus) __select.focus(); \
               var orect = __rapidon_rect(el); \
               var oclick = new MouseEvent('click', \
                 {bubbles:true, cancelable:true, composed:true, \
                  button:0, detail:1, view:window, \
                  clientX: Math.floor(orect.x + orect.width / 2), \
                  clientY: Math.floor(orect.y + orect.height / 2)}); \
               if (__rapidon_dispatch(el, oclick)) \
                 __rapidon_activate(el); \
               return {ok:true, value:null}; \
             } \
             var point = __rapidon_inview_center(el); \
             if (!point) \
               return {ok:false, error:'not interactable', \
                 message:'element centre point is outside the viewport'}; \
             var state = __rapidon_input_state(); \
             var src = state.pointers['__element_click']; \
             if (!src) { \
               src = state.pointers['__element_click'] = { \
                 x: 0, y: 0, buttons: 0, target: null, \
                 downTarget: null, downX: 0, downY: 0, \
                 pointerId: state.nextPointerId++, \
                 pointerType: 'mouse', isPrimary: true}; \
             } \
             __rapidon_pointer_move(src, point.x, point.y); \
             __rapidon_pointer_down(src, 0); \
             __rapidon_pointer_up(src, 0); \
             return {ok:true, value:null};",
        );
        self.eval_protocol(&body)?;
        self.inner.settle(3_000).await;
        self.prune_frame_stack();
        Ok(())
    }

    /// Type into an element (W3C element send keys).
    ///
    /// - `input[type=file]`: `text` is one local file path, or several
    ///   separated by `\n` for `multiple` inputs. Files are read on
    ///   the driver host and handed to the engine's file-input helper,
    ///   which builds real `File` objects and fires input/change.
    ///   A missing file is `invalid argument`, never a fake upload.
    /// - Other elements: real keydown/keyup dispatch with default
    ///   behaviour (insertion at the caret, Backspace/Delete, Tab
    ///   focus traversal, Enter form submit, Shift/Control/Alt/Meta
    ///   chords via the WebDriver special keys U+E000..U+E03D).
    ///   Typing into a freshly focused element appends (caret at
    ///   the end); an already-focused element keeps its selection,
    ///   so Ctrl+A then typing replaces it.
    pub async fn element_send_keys(
        &mut self,
        id: &str,
        text: &str,
        strict_file_interactability: bool,
    ) -> Result<()> {
        self.check_element_frame(id)?;
        let probe = Self::element_body(
            id,
            "return {ok:true, value:{ \
               file: el.tagName === 'INPUT' && \
                     (el.getAttribute('type') || '').toLowerCase() === 'file', \
               multiple: el.hasAttribute && el.hasAttribute('multiple'), \
               disabled: !!el.disabled, \
               displayed: __rapidon_displayed(el)}};",
        );
        let info = self.eval_protocol(&probe)?;
        if info["disabled"].as_bool() == Some(true) {
            return Err(EngineError::NotInteractable(
                "element is disabled".into(),
            ));
        }
        if info["file"].as_bool() == Some(true) {
            if strict_file_interactability
                && info["displayed"].as_bool() != Some(true)
            {
                return Err(EngineError::NotInteractable(
                    "file input is not displayed and                      strictFileInteractability is on"
                        .into(),
                ));
            }
            return self
                .element_upload_files(id, text, &info, strict_file_interactability)
                .await;
        }
        let t = serde_json::to_string(text).unwrap();
        let body = Self::element_body(
            id,
            &format!(
                "if (!__rapidon_displayed(el)) \
                   return {{ok:false, error:'not interactable', \
                     message:'element is not displayed'}}; \
                 if (!__rapidon_is_editable(el) && el.tagName !== 'SELECT' && \
                     ['BUTTON','A','INPUT'].indexOf(el.tagName) === -1 && \
                     !(el.getAttribute && el.getAttribute('tabindex') !== null)) \
                   return {{ok:false, error:'not interactable', \
                     message:'element is not editable or focusable'}}; \
                 var __r = __rapidon_rect(el); \
                 if (el.scrollIntoView && \
                     (__r.x < 0 || __r.y < 0 || \
                      __r.x + __r.width > window.innerWidth || \
                      __r.y + __r.height > window.innerHeight)) {{ \
                   try {{ el.scrollIntoView({{block:'center', \
                     inline:'center'}}); }} catch (e) {{}} \
                 }} \
                 __rapidon_type(el, {t}); \
                 return {{ok:true, value:null}};"
            ),
        );
        self.eval_protocol(&body)?;
        if self.inner.has_pending_navigation() {
            self.inner.settle(3_000).await;
            self.prune_frame_stack();
        }
        Ok(())
    }

    async fn element_upload_files(
        &mut self,
        id: &str,
        text: &str,
        info: &Value,
        strict_file_interactability: bool,
    ) -> Result<()> {
        let paths: Vec<&str> = text.split('\n').filter(|p| !p.is_empty()).collect();
        if paths.is_empty() {
            return Err(EngineError::InvalidArgument(
                "file upload requires at least one file path".into(),
            ));
        }
        if paths.len() > 1 && info["multiple"].as_bool() != Some(true) {
            return Err(EngineError::InvalidArgument(
                "multiple files sent to a file input without the                  multiple attribute"
                    .into(),
            ));
        }
        let mut specs = Vec::new();
        for path in &paths {
            let bytes = std::fs::read(path).map_err(|e| {
                EngineError::InvalidArgument(format!(
                    "cannot read upload file {path:?}: {e}"
                ))
            })?;
            let name = std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            specs.push(json!({
                "name": name,
                "type": guess_mime_type(path),
                "b64": base64_encode(&bytes),
            }));
        }
        let specs_js = serde_json::to_string(&specs).unwrap();
        let strict = strict_file_interactability;
        let body = Self::element_body(
            id,
            &format!(
                "var owner = el.ownerDocument && el.ownerDocument.defaultView \
                   ? el.ownerDocument.defaultView : window; \
                 if (typeof owner.__obscura_setInputFiles !== 'function') \
                   return {{ok:false, error:'unsupported', \
                     message:'engine file-input helper unavailable'}}; \
                 if ({strict} && el.focus) {{ \
                   try {{ el.focus(); }} catch (e) {{}} \
                 }} \
                 var ok = owner.__obscura_setInputFiles(el, {specs_js}, false, true); \
                 if (!ok) return {{ok:false, error:'invalid element state', \
                   message:'could not set files on the input element'}}; \
                 return {{ok:true, value:null}};"
            ),
        );
        self.eval_protocol(&body)?;
        self.inner.settle(1_000).await;
        Ok(())
    }

    pub fn element_clear(&mut self, id: &str) -> Result<()> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            "if (el.disabled || el.readOnly) \
               return {ok:false, error:'invalid element state', \
                       message:'element is disabled or read-only'}; \
             if (el.isContentEditable) { el.textContent = ''; } \
             else if ('value' in el) { __rapidon_set_value(el, ''); } \
             else return {ok:false, error:'invalid element state', \
                           message:'element is not editable'}; \
             try { __rapidon_dispatch(el, new Event('input', {bubbles:true})); \
                   __rapidon_dispatch(el, new Event('change', {bubbles:true})); } catch(e){} \
             return {ok:true, value:null};",
        );
        self.eval_protocol(&body)?;
        Ok(())
    }

    /// W3C/JSONWP element submit (round 7 task 5): submit the
    /// form this element belongs to — the element itself when it
    /// is a `<form>`, its form owner (`el.form`, covering the
    /// `form=` attribute) or nearest `<form>` ancestor otherwise.
    /// One cancelable `submit` event is dispatched; if a handler
    /// calls `preventDefault()` nothing is sent. Otherwise
    /// `form.submit()` performs the real submission (the method
    /// itself fires no second event). No form at all is an
    /// explicit `no such element`, never a silent no-op.
    pub async fn element_submit(&mut self, id: &str) -> Result<()> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            "var form = el.tagName === 'FORM' ? el \
               : (el.form || (el.closest ? el.closest('form') : null)); \
             if (!form) return {ok:false, error:'no such element', \
               message:'element is not inside a form and has no form owner'}; \
             var event = new Event('submit', \
               {bubbles:true, cancelable:true}); \
             if (form.dispatchEvent(event)) form.submit(); \
             return {ok:true, value:null};",
        );
        self.eval_protocol(&body)?;
        self.inner.settle(3_000).await;
        self.prune_frame_stack();
        Ok(())
    }

    pub fn element_text(&mut self, id: &str) -> Result<String> {
        self.check_element_frame(id)?;
        let body = Self::element_body(id, "return {ok:true, value: __rapidon_text(el)};");
        Ok(self
            .eval_protocol(&body)?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    /// Attribute read with Selenium-atom semantics for the properties
    /// users actually assert on: `value` returns the current value,
    /// boolean properties return "true"/null, `href`/`src` return the
    /// resolved absolute URL. Everything else is `getAttribute`.
    pub fn element_attribute(&mut self, id: &str, name: &str) -> Result<Value> {
        self.check_element_frame(id)?;
        let n = serde_json::to_string(name).unwrap();
        let body = Self::element_body(
            id,
            &format!(
                "var __name = {n}; \
                 if (__name === 'value' && 'value' in el) \
                   return {{ok:true, value: String(el.value)}}; \
                 if (['checked','selected','disabled','readonly','multiple',\
                       'required'].indexOf(__name) !== -1 && __name in el) \
                   return {{ok:true, value: el[__name] ? 'true' : null}}; \
                 if ((__name === 'href' || __name === 'src') && \
                     el.getAttribute(__name) !== null && el[__name]) \
                   return {{ok:true, value: String(el[__name])}}; \
                 return {{ok:true, value: el.getAttribute(__name)}};"
            ),
        );
        self.eval_protocol(&body)
    }

    pub fn element_property(&mut self, id: &str, name: &str) -> Result<Value> {
        self.check_element_frame(id)?;
        let n = serde_json::to_string(name).unwrap();
        let body = Self::element_body(
            id,
            &format!("return {{ok:true, value: __rapidon_wrap(el[{n}])}};"),
        );
        self.eval_protocol(&body)
    }

    pub fn element_displayed(&mut self, id: &str) -> Result<bool> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            "return {ok:true, value: __rapidon_displayed(el)};",
        );
        Ok(self.eval_protocol(&body)?.as_bool().unwrap_or(false))
    }

    pub fn element_enabled(&mut self, id: &str) -> Result<bool> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            "if (el.disabled) return {ok:true, value:false}; \
             var __fs = el.closest ? el.closest('fieldset[disabled]') : null; \
             return {ok:true, value: !__fs};",
        );
        Ok(self.eval_protocol(&body)?.as_bool().unwrap_or(false))
    }

    pub fn element_selected(&mut self, id: &str) -> Result<bool> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            // A single-select's first option is implicitly
            // selected when nothing was chosen yet; the
            // engine's option.selected does not reflect that,
            // so the select's selectedIndex decides.
            "var sel = el.tagName === 'OPTION' && el.closest \
               ? el.closest('select') : null; \
             var implicit = false; \
             if (sel && !sel.multiple && sel.options) { \
               var idx = sel.selectedIndex; \
               if (idx === undefined || idx === null || idx < 0) idx = 0; \
               implicit = sel.options[idx] === el && !el.disabled; \
             } \
             return {ok:true, value: el.checked === true || \
               el.selected === true || implicit};",
        );
        Ok(self.eval_protocol(&body)?.as_bool().unwrap_or(false))
    }

    pub fn element_name(&mut self, id: &str) -> Result<String> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            "return {ok:true, value: String(el.tagName).toLowerCase()};",
        );
        Ok(self
            .eval_protocol(&body)?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    pub fn element_rect(&mut self, id: &str) -> Result<Value> {
        self.check_element_frame(id)?;
        let body = Self::element_body(
            id,
            "return {ok:true, value: __rapidon_rect(el)};",
        );
        self.eval_protocol(&body)
    }

    pub fn element_css(&mut self, id: &str, property: &str) -> Result<String> {
        self.check_element_frame(id)?;
        let p = serde_json::to_string(property).unwrap();
        let body = Self::element_body(
            id,
            &format!(
                "return {{ok:true, value: \
                   getComputedStyle(el).getPropertyValue({p})}};"
            ),
        );
        Ok(self
            .eval_protocol(&body)?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    // -- frames ---------------------------------------------------------

    /// Switch the current browsing context (W3C `POST /frame`).
    /// Evaluation then happens in that frame's own realm, so
    /// cross-origin child frames work the way they do in a real
    /// driver, not through same-origin DOM access.
    pub async fn switch_frame(&mut self, target: &FrameTarget) -> Result<()> {
        match target {
            FrameTarget::Top => {
                self.clear_frame_stack();
                Ok(())
            }
            FrameTarget::Context(context_id) => {
                let stack = self.frame_stack_for_context(*context_id)?;
                self.frame_stack = stack;
                self.sync_frame_context_stack();
                Ok(())
            }
            FrameTarget::Index(index) => {
                if *index < 0 {
                    return Err(EngineError::NoSuchFrame(format!(
                        "frame index {index} is negative"
                    )));
                }
                let frame_id = self
                    .resolve_frame(&format!(
                        "var frames = document.querySelectorAll('iframe, frame'); \
                         var el = frames[{index}]; \
                         if (!el) return {{ok:false, error:'no such frame', \
                           message:'no frame at index {index} (' + \
                             frames.length + ' frames in current document)'}}; \
                         return {{ok:true, value: [el._frameId || 0, \
                           (el._iframeLoadingUrl && \
                            el._iframeLoadedUrl !== el._iframeLoadingUrl) ? 1 : 0]}};"
                    ))
                    .await?;
                self.frame_stack.push(frame_id);
                self.sync_frame_context_stack();
                Ok(())
            }
            FrameTarget::NameOrId(name) => {
                let name_js = serde_json::to_string(name).unwrap();
                let frame_id = self
                    .resolve_frame(&format!(
                        "var frames = document.querySelectorAll('iframe, frame'); \
                         var found = null; \
                         for (var i = 0; i < frames.length; i++) {{ \
                           if (frames[i].getAttribute('name') === {name_js}) \
                             {{ found = frames[i]; break; }} \
                         }} \
                         if (!found) for (var i = 0; i < frames.length; i++) {{ \
                           if (frames[i].id === {name_js}) \
                             {{ found = frames[i]; break; }} \
                         }} \
                         if (!found) return {{ok:false, error:'no such frame', \
                           message:'no frame with name or id ' + {name_js}}}; \
                         return {{ok:true, value: [found._frameId || 0, \
                           (found._iframeLoadingUrl && \
                            found._iframeLoadedUrl !== found._iframeLoadingUrl) ? 1 : 0]}};"
                    ))
                    .await?;
                self.frame_stack.push(frame_id);
                self.sync_frame_context_stack();
                Ok(())
            }
            FrameTarget::Element(id) => {
                self.check_element_frame(id)?;
                let body = Self::element_body(
                    id,
                    "if (el.localName !== 'iframe' && el.localName !== 'frame') \
                       return {ok:false, error:'no such frame', \
                         message:'element is not a frame element'}; \
                     return {ok:true, value: [el._frameId || 0, \
                       (el._iframeLoadingUrl && \
                        el._iframeLoadedUrl !== el._iframeLoadingUrl) ? 1 : 0]};",
                );
                let frame_id = self.resolve_frame(&body).await?;
                self.frame_stack.push(frame_id);
                self.sync_frame_context_stack();
                Ok(())
            }
        }
    }

    /// Resolve a frame element (in the current document) to its
    /// engine realm id, settling first so a just-added frame has
    /// loaded. A frame element whose realm never appears is
    /// `no such frame`, with the reason named.
    async fn resolve_frame(&mut self, body: &str) -> Result<u32> {
        for attempt in 0..3 {
            let value = self.eval_protocol(body)?;
            // Bodies return [frame_id, still_loading]. A frame
            // whose src is still fetching already has its initial
            // about:blank realm, so switching succeeds; but the
            // fetch only advances while the event loop is pumped,
            // and a client polling switch/document.URL/parent
            // would otherwise starve it forever (WPT back/forward
            // iframe in a fresh window). Settle briefly to pump
            // the load, then re-resolve to the loaded realm; if
            // it is still loading after that, accept the initial
            // realm (switching to a loading frame is valid).
            let (frame_id, loading) = match value.as_array() {
                Some(pair) => (
                    pair.first().and_then(Value::as_u64).unwrap_or(0),
                    pair.get(1).and_then(Value::as_u64).unwrap_or(0) != 0,
                ),
                None => (value.as_u64().unwrap_or(0), false),
            };
            if frame_id > 0
                && self
                    .inner
                    .frames
                    .iter()
                    .any(|f| f.frame_id() == frame_id as u32)
            {
                if !loading || attempt == 2 {
                    return Ok(frame_id as u32);
                }
            }
            if attempt < 2 {
                self.inner.settle(700).await;
            }
        }
        Err(EngineError::NoSuchFrame(
            "frame element exists but its document has not loaded \
             (no engine realm for it)"
                .into(),
        ))
    }

    pub fn parent_frame(&mut self) {
        self.frame_stack.pop();
        self.frame_context_stack.pop();
    }

    /// Restore the classic frame stack to a chain of browsing
    /// contexts (top-first). Used when the selected frame was
    /// removed and the client switches to its parent: the
    /// engine may already have pruned the dead frame, so a
    /// plain pop would overshoot.
    pub fn restore_frame_contexts(
        &mut self,
        context_ids: &[u32],
    ) -> Result<()> {
        let mut stack = Vec::new();
        for context_id in context_ids {
            stack.push(self.frame_for_context(*context_id)?.ok_or_else(
                || {
                    EngineError::NoSuchFrame(
                        "top-level context in frame chain".into(),
                    )
                },
            )?);
        }
        self.frame_stack = stack;
        self.sync_frame_context_stack();
        Ok(())
    }

    // -- alerts ---------------------------------------------------------

    /// Text of the open modal dialog, if any.
    pub fn alert_text(&mut self) -> Result<String> {
        if let Some(dialog) = self.dialogs.pending() {
            return Ok(dialog.message);
        }
        let value = self.eval_protocol(
            "var q = window.__rapidon_dialogs || []; \
             if (q.length === 0) return {ok:false, error:'no such alert', \
               message:'no alert is open'}; \
             return {ok:true, value: q[0].message};",
        )?;
        Ok(value.as_str().unwrap_or("").to_string())
    }

    pub async fn alert_accept(&mut self) -> Result<()> {
        if self.dialogs.is_open() {
            return self.dialogs.accept();
        }
        self.alert_close().await
    }

    pub async fn alert_dismiss(&mut self) -> Result<()> {
        if self.dialogs.is_open() {
            return self.dialogs.dismiss();
        }
        self.alert_close().await
    }

    async fn alert_close(&mut self) -> Result<()> {
        self.eval_protocol(
            "var q = window.__rapidon_dialogs || []; \
             if (q.length === 0) return {ok:false, error:'no such alert', \
               message:'no alert is open'}; \
             q.shift(); \
             return {ok:true, value:null};",
        )?;
        self.inner.settle(1_000).await;
        self.prune_frame_stack();
        Ok(())
    }

    /// Record text for the open prompt; it becomes the value
    /// `prompt()` returns to the frozen page JS on accept. Sending
    /// text to a non-prompt dialog is `element not interactable`,
    /// per W3C.
    pub fn alert_send_text(&mut self, text: &str) -> Result<()> {
        if self.dialogs.is_open() {
            return self.dialogs.send_text(text);
        }
        let text_js = serde_json::to_string(text).unwrap();
        self.eval_protocol(&format!(
            "var q = window.__rapidon_dialogs || []; \
             if (q.length === 0) return {{ok:false, error:'no such alert', \
               message:'no alert is open'}}; \
             if (q[0].type !== 'prompt') \
               return {{ok:false, error:'not interactable', \
                 message:'cannot send text to a ' + q[0].type + ' dialog'}}; \
             q[0].enteredText = {text_js}; \
             return {{ok:true, value:null}};"
        ))?;
        Ok(())
    }

    // -- actions --------------------------------------------------------

    /// W3C Actions (`POST /actions`): pointer/key/wheel/none sources
    /// aligned into ticks. Pointer and key state persist across
    /// calls until `release_actions`, per spec.
    /// Frame-id stack from the top document down to a browsing
    /// context, for operations that run in the classic current
    /// frame (actions) addressed to a child context.
    fn frame_stack_for_context(&mut self, context_id: u32) -> Result<Vec<u32>> {
        if context_id == 0 {
            return Ok(Vec::new());
        }
        let contexts = self.child_contexts();
        let mut stack = Vec::new();
        let mut current = context_id;
        for _ in 0..=contexts.len() {
            let Some(context) = contexts
                .iter()
                .find(|context| context.context_id == current)
            else {
                return Err(EngineError::NoSuchFrame(format!(
                    "no such frame: browsing context {context_id} is \
                     not attached to this page"
                )));
            };
            let Some(frame_id) = context.frame_id else {
                return Err(EngineError::NoSuchFrame(format!(
                    "browsing context {current} has no document realm"
                )));
            };
            stack.push(frame_id);
            if context.parent_context_id == 0 {
                stack.reverse();
                return Ok(stack);
            }
            current = context.parent_context_id;
        }
        Err(EngineError::NoSuchFrame(format!(
            "browsing context {context_id} has a cyclic parent chain"
        )))
    }

    /// `perform_actions` addressed to a browsing context: the
    /// classic frame stack is swapped for the duration and
    /// restored after, whatever the outcome.
    pub async fn perform_actions_in_context(
        &mut self,
        context_id: u32,
        payload: &Value,
    ) -> Result<()> {
        let stack = self.frame_stack_for_context(context_id)?;
        let previous = std::mem::replace(&mut self.frame_stack, stack);
        let previous_contexts = std::mem::take(&mut self.frame_context_stack);
        self.sync_frame_context_stack();
        let result = self.perform_actions(payload).await;
        self.frame_stack = previous;
        self.frame_context_stack = previous_contexts;
        result
    }

    /// `release_actions` addressed to a browsing context.
    pub async fn release_actions_in_context(
        &mut self,
        context_id: u32,
    ) -> Result<()> {
        let stack = self.frame_stack_for_context(context_id)?;
        let previous = std::mem::replace(&mut self.frame_stack, stack);
        let previous_contexts = std::mem::take(&mut self.frame_context_stack);
        self.sync_frame_context_stack();
        let result = self.release_actions();
        self.frame_stack = previous;
        self.frame_context_stack = previous_contexts;
        result
    }

    pub async fn perform_actions(&mut self, payload: &Value) -> Result<()> {
        // Touch pointer sources need the engine touch surface
        // (Touch/TouchEvent constructors, maxTouchPoints) live
        // in the document before the tick runs (L4).
        let wants_touch = payload
            .get("actions")
            .and_then(|v| v.as_array())
            .map(|sources| {
                sources.iter().any(|source| {
                    source
                        .get("parameters")
                        .and_then(|p| p.get("pointerType"))
                        .and_then(|v| v.as_str())
                        == Some("touch")
                })
            })
            .unwrap_or(false);
        if wants_touch {
            self.inner.set_touch_points(10);
        }
        let ticks = actions_to_ticks(payload)?;
        // Click-count (dblclick) tracking does not chain
        // across separate perform-actions calls: two single
        // clicks in two performs are two clicks, not a
        // double click (WPT release_actions tentative test;
        // w3c/webdriver#1772). A double click inside one
        // perform still chains.
        let _ = self.eval_protocol(
            "__rapidon_input_state().lastClick = null; \
             return {ok:true, value:null};",
        );
        let tick_count = ticks.len();
        for (tick_index, tick) in ticks.into_iter().enumerate() {
            let pause_ms = tick
                .iter()
                .filter(|a| a["type"] == "pause")
                .filter_map(|a| a["duration"].as_u64())
                .max()
                .unwrap_or(0);
            // A pointerMove/scroll duration is time spent moving;
            // honour it as a wait before the tick lands
            // (hover/drag timing).
            let move_ms = tick
                .iter()
                .filter(|a| a["type"] == "pointerMove" || a["type"] == "scroll")
                .filter_map(|a| a["duration"].as_f64())
                .fold(0.0_f64, f64::max) as u64;
            let wait = pause_ms.max(move_ms);
            if wait > 0 {
                std::thread::sleep(Duration::from_millis(wait.min(60_000)));
            }
            let tick_js = serde_json::to_string(&tick).unwrap();
            let body = format!(
                "__rapidon_perform_tick({tick_js}); \
                 return {{ok:true, value:null}};"
            );
            self.eval_protocol(&body)?;
            self.inner.settle(300).await;
            // A handler that closed the browsing context
            // (window.close() on keydown/pointerdown) makes
            // the remaining ticks address a gone context:
            // no such window, not silent success.
            if tick_index + 1 < tick_count {
                let closed = self
                    .eval_protocol_in(
                        None,
                        "var q = window.__rapidon_proxy_actions || []; \
                         var found = false; \
                         for (var i = 0; i < q.length; i++) { \
                           if (q[i].id === '__self__' && \
                               q[i].action === 'close') found = true; \
                         } \
                         return {ok:true, value:found};",
                    )
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if closed {
                    return Err(EngineError::NoSuchWindow(
                        "browsing context was closed during \
                         perform actions"
                            .into(),
                    ));
                }
            }
        }
        self.inner.settle(1_500).await;
        self.prune_frame_stack();
        Ok(())
    }

    pub fn release_actions(&mut self) -> Result<()> {
        self.eval_protocol(
            "__rapidon_release_actions(); return {ok:true, value:null};",
        )?;
        Ok(())
    }

    // -- emulation / interception / queues (round 4) -------------------

    pub fn emulation(&self) -> &Arc<Mutex<EmulationState>> {
        &self.emulation
    }

    pub fn intercept(&self) -> &Arc<Mutex<InterceptState>> {
        &self.intercept
    }

    fn refresh_preload(&mut self) {
        let emulation = self.emulation.lock().unwrap().clone();
        let mut scripts = vec![preload_script(&self.behavior, &emulation)];
        scripts.extend(self.extra_preload_scripts.iter().cloned());
        self.inner.set_preload_scripts(scripts);
    }

    /// Replace the driver-supplied preload scripts (BiDi
    /// script.addPreloadScript) for this page. They run in
    /// every new document (top and frames) before page
    /// scripts, after the engine preload. Takes effect on
    /// the next navigation / frame creation, never
    /// retroactively in the current document.
    pub fn set_extra_preload_scripts(&mut self, scripts: Vec<String>) {
        self.extra_preload_scripts = scripts;
        self.refresh_preload();
    }

    /// Push the current emulation snapshot into the top document and
    /// every frame realm, and re-apply the engine-level surfaces
    /// (locale override, media preferences) for this page.
    pub fn apply_emulation(&mut self) {
        let emulation = self.emulation.lock().unwrap().clone();
        self.inner
            .set_locale_override(emulation.locale.clone());
        self.inner.set_media_preferences(
            emulation.reduced_motion,
            emulation.dark_color_scheme,
        );
        self.refresh_preload();
        let snapshot =
            serde_json::to_string(&emulation.snapshot_json()).unwrap();
        let body = format!(
            "if (typeof window.__rapidon_apply_emulation === 'function') \
               window.__rapidon_apply_emulation({snapshot}); \
             return {{ok:true, value:null}};"
        );
        let _ = self.eval_protocol_in(None, &body);
        let frame_ids: Vec<u32> =
            self.inner.frames.iter().map(|f| f.frame_id()).collect();
        for frame_id in frame_ids {
            let _ = self.eval_protocol_in(Some(frame_id), &body);
        }
        self.clipboard_synced_version = emulation.clipboard_version;
    }

    /// Apply the session locale: engine `navigator.language`,
    /// `Accept-Language` on the wire, and the Intl default locale.
    pub async fn set_locale(&mut self, locale: Option<String>) -> Result<()> {
        if let Some(locale) = &locale {
            validate_locale(locale)?;
            self.validate_intl(Some(locale), None)?;
        }
        {
            let mut state = self.emulation.lock().unwrap();
            state.locale = locale.clone();
        }
        let accept_language = match &locale {
            Some(locale) => {
                let base = locale.split('-').next().unwrap_or(locale);
                if base == locale {
                    locale.clone()
                } else {
                    format!("{locale},{base};q=0.9")
                }
            }
            None => "en-US,en;q=0.9".to_string(),
        };
        self.inner
            .http_client
            .set_accept_language(&accept_language)
            .await;
        self.apply_emulation();
        Ok(())
    }

    pub fn set_timezone(&mut self, timezone: Option<String>) -> Result<()> {
        if let Some(timezone) = &timezone {
            validate_timezone(timezone)?;
            self.validate_intl(None, Some(timezone))?;
        }
        self.emulation.lock().unwrap().timezone = timezone;
        self.apply_emulation();
        Ok(())
    }

    /// Verify locale/timezone against the page's real ICU. A tag ICU
    /// rejects is an invalid argument here, not a silent no-op later.
    pub fn validate_intl(
        &mut self,
        locale: Option<&str>,
        timezone: Option<&str>,
    ) -> Result<()> {
        if !self.inner.has_js() {
            return Ok(());
        }
        let locale_js = serde_json::to_string(&locale).unwrap();
        let timezone_js = serde_json::to_string(&timezone).unwrap();
        let body = format!(
            "try {{ \
               if ({locale_js}) new Intl.DateTimeFormat({locale_js}); \
               if ({timezone_js}) new Intl.DateTimeFormat(undefined, \
                 {{timeZone: {timezone_js}}}); \
               return {{ok:true, value:null}}; \
             }} catch (e) {{ \
               return {{ok:false, error:'invalid argument', \
                        message: String((e && e.message) || e)}}; \
             }}"
        );
        self.eval_protocol_in(None, &body)?;
        Ok(())
    }

    pub fn set_geolocation(&mut self, geo: Option<Geolocation>) -> Result<()> {
        if let Some(geo) = geo {
            if !(-90.0..=90.0).contains(&geo.latitude)
                || !(-180.0..=180.0).contains(&geo.longitude)
                || geo.accuracy < 0.0
            {
                return Err(EngineError::InvalidArgument(format!(
                    "geolocation out of range: latitude {} (must be -90..90), \
                     longitude {} (must be -180..180), accuracy {}",
                    geo.latitude, geo.longitude, geo.accuracy
                )));
            }
        }
        self.emulation.lock().unwrap().geolocation = geo;
        self.apply_emulation();
        Ok(())
    }

    pub fn set_permission(&mut self, name: &str, state: &str) -> Result<()> {
        validate_permission(name, state)?;
        self.emulation
            .lock()
            .unwrap()
            .permissions
            .insert(name.to_string(), state.to_string());
        self.apply_emulation();
        Ok(())
    }

    /// Per-origin permission (round 100%, C1: BiDi
    /// permissions.setPermission with an origin). Wins over
    /// the session-wide state for documents on that origin.
    pub fn set_permission_origin(
        &mut self,
        name: &str,
        state: &str,
        origin: &str,
        user_context: Option<&str>,
    ) -> Result<()> {
        validate_permission(name, state)?;
        let key = match user_context {
            Some(user_context) => {
                format!("{origin}\n{name}\n{user_context}")
            }
            None => format!("{origin}\n{name}"),
        };
        self.emulation
            .lock()
            .unwrap()
            .permissions_by_origin
            .insert(key, state.to_string());
        self.apply_emulation();
        Ok(())
    }

    pub fn clear_permissions(&mut self) {
        let mut state = self.emulation.lock().unwrap();
        state.permissions.clear();
        state.permissions_by_origin.clear();
        drop(state);
        self.apply_emulation();
    }

    pub fn set_media_preferences(&mut self, dark: bool, reduced: bool) {
        {
            let mut state = self.emulation.lock().unwrap();
            state.dark_color_scheme = dark;
            state.reduced_motion = reduced;
        }
        self.apply_emulation();
    }

    /// CDP Emulation.setTouchEmulationEnabled: real
    /// navigator.maxTouchPoints in open + future documents.
    pub fn set_touch_points(&mut self, points: Option<u32>) {
        self.emulation.lock().unwrap().touch_points = points;
        if let Some(points) = points {
            self.inner.set_touch_points(points.min(255) as u8);
        }
        self.apply_emulation();
    }

    /// BiDi network.setCacheBehavior / CDP Network.setCacheDisabled:
    /// bypass the engine resource cache and send no-cache.
    pub fn set_cache_bypass(&mut self, bypass: bool) {
        self.emulation.lock().unwrap().cache_bypass = bypass;
        self.inner.http_client.set_cache_bypass(bypass);
        self.apply_emulation();
    }

    /// CDP Network.setBypassServiceWorker: navigation + fetch
    /// interception by service workers is skipped while set.
    pub fn set_bypass_service_worker(&mut self, bypass: bool) {
        self.emulation.lock().unwrap().bypass_service_worker = bypass;
        self.inner.set_bypass_service_worker(bypass);
        self.apply_emulation();
    }

    /// BiDi browsingContext.setBypassCSP: the engine CSP gate
    /// (inline/external script + connect-src) is lifted.
    pub fn set_bypass_csp(&mut self, bypass: bool) {
        self.emulation.lock().unwrap().bypass_csp = bypass;
        self.inner.set_bypass_csp(bypass);
        self.apply_emulation();
    }

    pub fn set_clipboard_text(&mut self, text: String) {
        {
            let mut state = self.emulation.lock().unwrap();
            state.clipboard_text = text;
            state.clipboard_version += 1;
        }
        self.apply_emulation();
    }

    /// Drain a clipboard write the page made (`navigator.clipboard`)
    /// into the shared session store. Returns true when it changed,
    /// so the driver can sync the other windows.
    pub fn drain_clipboard(&mut self) -> bool {
        let body = "var v = window.__rapidon_clipboard_out; \
                    window.__rapidon_clipboard_out = null; \
                    return {ok:true, value: v === undefined ? null : v};";
        let mut found: Option<String> = None;
        if let Ok(value) = self.eval_protocol_in(None, body) {
            if let Some(text) = value.as_str() {
                found = Some(text.to_string());
            }
        }
        let frame_ids: Vec<u32> =
            self.inner.frames.iter().map(|f| f.frame_id()).collect();
        for frame_id in frame_ids {
            if let Ok(value) = self.eval_protocol_in(Some(frame_id), body) {
                if let Some(text) = value.as_str() {
                    found = Some(text.to_string());
                }
            }
        }
        match found {
            Some(text) => {
                let mut state = self.emulation.lock().unwrap();
                if state.clipboard_text != text {
                    state.clipboard_text = text;
                    state.clipboard_version += 1;
                    self.clipboard_synced_version = state.clipboard_version;
                    return true;
                }
                false
            }
            None => false,
        }
    }

    /// Sync the shared clipboard into this page when another window
    /// (or the driver endpoint) changed it since the last sync.
    pub fn sync_clipboard(&mut self) {
        let version = self.emulation.lock().unwrap().clipboard_version;
        if version != self.clipboard_synced_version {
            self.apply_emulation();
        }
    }

    /// Wire engine interception for this page: spawn the resolver
    /// thread once, then enable. The thread ends when the page (and
    /// with it the engine's sender) is dropped.
    /// Engine page id (the `page_id` intercepted requests
    /// carry), for driver context registration.
    pub fn page_id(&self) -> &str {
        &self.inner.id
    }

    /// Current document identity for navigation-event
    /// diffing (see vendor Page::document_history_start).
    pub fn document_history_start(&self) -> usize {
        self.inner.document_history_start()
    }

    pub fn wire_interception(&mut self) {
        if !self.intercept_wired {
            let mut receiver = self.inner.enable_interception();
            let state = self.intercept.clone();
            std::thread::Builder::new()
                .name("rapidon-intercept-resolver".to_string())
                .spawn(move || {
                    while let Some(request) = receiver.blocking_recv() {
                        resolve_intercepted(state.clone(), request);
                    }
                })
                .expect("spawn interception resolver thread");
            self.intercept_wired = true;
        }
        self.inner.enable_intercept(true);
        let mask = self.intercept.lock().unwrap().phase_mask();
        self.inner.set_intercept_phase_mask(mask);
    }

    pub fn set_interception_engine_enabled(&mut self, enabled: bool) {
        self.sync_network_conditions();
        if enabled {
            self.wire_interception();
        } else if self.intercept_wired {
            self.inner.enable_intercept(false);
        }
    }

    /// Push bandwidth throttling into the engine HTTP client.
    /// Called on every interception sync; the driver may also call
    /// it directly after changing network conditions.
    pub fn sync_network_conditions(&mut self) {
        let (download_bps, upload_bps) = {
            let state = self.intercept.lock().unwrap();
            (state.download_bps, state.upload_bps)
        };
        self.inner.http_client
            .set_network_throughput(download_bps, upload_bps);
    }

    /// Drain every page->driver queue (clipboard write, downloads,
    /// window.open requests, WindowProxy actions) from the top
    /// document and all frames in ONE tiny evaluation per realm.
    ///
    /// This runs after every WebDriver command, so it deliberately
    /// bypasses eval_protocol: that wraps bodies in the 34KB
    /// JS_PRELUDE, and parsing it four times per command cost
    /// several milliseconds of pure overhead on every command.
    /// Returns (clipboard_changed, downloads, opens, actions).
    pub fn drain_page_queues(
        &mut self,
    ) -> (bool, Vec<Value>, Vec<Value>, Vec<Value>) {
        // Pristine intrinsics swapped in, as eval_protocol_in:
        // this drain runs after every command and must not call
        // page replacements of built-ins.
        const SCRIPT: &str = "(function(){ var __swap = window.__rapidon_swap_intrinsics; if (__swap) __swap(true); try {             var clip = window.__rapidon_clipboard_out;             window.__rapidon_clipboard_out = null;             var downloads = window.__rapidon_downloads || [];             window.__rapidon_downloads = [];             var opens = window.__rapidon_window_opens || [];             window.__rapidon_window_opens = [];             var actions = window.__rapidon_proxy_actions || [];             window.__rapidon_proxy_actions = [];             return {clipboard: clip === undefined ? null : clip,                     downloads: downloads, opens: opens,                     actions: actions}; } finally { if (__swap) __swap(false); } })()";
        let mut clipboard: Option<String> = None;
        let mut downloads = Vec::new();
        let mut opens = Vec::new();
        let mut actions = Vec::new();
        let mut absorb = |value: &Value,
                          clipboard: &mut Option<String>,
                          downloads: &mut Vec<Value>,
                          opens: &mut Vec<Value>,
                          actions: &mut Vec<Value>| {
            if let Some(text) = value.get("clipboard").and_then(|v| v.as_str()) {
                *clipboard = Some(text.to_string());
            }
            for (key, out) in [
                ("downloads", &mut *downloads),
                ("opens", &mut *opens),
                ("actions", &mut *actions),
            ] {
                if let Some(items) = value.get(key).and_then(|v| v.as_array()) {
                    out.extend(items.iter().cloned());
                }
            }
        };
        if self.inner.has_js() {
            if let Ok(value) = self.inner.evaluate_script(SCRIPT) {
                absorb(&value, &mut clipboard, &mut downloads, &mut opens, &mut actions);
            }
        }
        let frame_ids: Vec<u32> =
            self.inner.frames.iter().map(|f| f.frame_id()).collect();
        for frame_id in frame_ids {
            if let Some(index) = self
                .inner
                .frames
                .iter()
                .position(|f| f.frame_id() == frame_id)
            {
                if let Ok(value) = self.inner.evaluate_in_frame(index, SCRIPT) {
                    absorb(
                        &value,
                        &mut clipboard,
                        &mut downloads,
                        &mut opens,
                        &mut actions,
                    );
                }
            }
        }
        let clipboard_changed = match clipboard {
            Some(text) => {
                let mut state = self.emulation.lock().unwrap();
                if state.clipboard_text != text {
                    state.clipboard_text = text;
                    state.clipboard_version += 1;
                    self.clipboard_synced_version = state.clipboard_version;
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        (clipboard_changed, downloads, opens, actions)
    }

    /// Drain structured `window.open` requests ({id,url,target})
    /// from the top document and every frame.
    pub fn take_window_opens(&mut self) -> Vec<Value> {
        self.drain_queue("__rapidon_window_opens")
    }

    /// Drain WindowProxy actions (close/focus/navigate/write/
    /// postMessage/rename, plus `__self__` close) from every realm.
    pub fn take_proxy_actions(&mut self) -> Vec<Value> {
        self.drain_queue("__rapidon_proxy_actions")
    }

    /// Drain `a[download]` requests ({url,filename}) from every realm.
    pub fn take_download_requests(&mut self) -> Vec<Value> {
        self.drain_queue("__rapidon_downloads")
    }

    fn drain_queue(&mut self, name: &str) -> Vec<Value> {
        let body = format!(
            "var q = window.{name} || []; window.{name} = []; \
             return {{ok:true, value: q}};"
        );
        let mut out = Vec::new();
        if let Ok(value) = self.eval_protocol_in(None, &body) {
            if let Some(items) = value.as_array() {
                out.extend(items.iter().cloned());
            }
        }
        let frame_ids: Vec<u32> =
            self.inner.frames.iter().map(|f| f.frame_id()).collect();
        for frame_id in frame_ids {
            if let Ok(value) = self.eval_protocol_in(Some(frame_id), &body) {
                if let Some(items) = value.as_array() {
                    out.extend(items.iter().cloned());
                }
            }
        }
        out
    }

    /// Push real window state (closed/url/name) into this page's
    /// WindowProxy stubs.
    pub fn sync_proxies(&mut self, list: &Value) {
        let list_js = serde_json::to_string(list).unwrap();
        let body = format!(
            "if (typeof window.__rapidon_sync_proxies === 'function') \
               window.__rapidon_sync_proxies({list_js}); \
             return {{ok:true, value:null}};"
        );
        let _ = self.eval_protocol_in(None, &body);
    }

    pub fn set_opener(&mut self, handle: &str, url: &str, name: &str) {
        let body = format!(
            "if (typeof window.__rapidon_set_opener === 'function') \
               window.__rapidon_set_opener({}, {}, {}); \
             return {{ok:true, value:null}};",
            serde_json::to_string(handle).unwrap(),
            serde_json::to_string(url).unwrap(),
            serde_json::to_string(name).unwrap(),
        );
        let _ = self.eval_protocol_in(None, &body);
    }

    pub fn deliver_message(
        &mut self,
        data: &Value,
        origin: &str,
        source_handle: Option<&str>,
    ) {
        let body = format!(
            "if (typeof window.__rapidon_deliver_message === 'function') \
               window.__rapidon_deliver_message({}, {}, {}); \
             return {{ok:true, value:null}};",
            serde_json::to_string(data).unwrap(),
            serde_json::to_string(origin).unwrap(),
            serde_json::to_string(&source_handle).unwrap(),
        );
        let _ = self.eval_protocol_in(None, &body);
    }

    /// Web Storage of the current frame's origin.
    pub fn storage_all(&mut self, kind: &str) -> Result<Value> {
        let store = storage_expr(kind)?;
        let body = format!(
            "var s = {store}; var out = {{}}; \
             for (var i = 0; i < s.length; i++) {{ \
               var k = s.key(i); out[k] = s.getItem(k); \
             }} \
             return {{ok:true, value: out}};"
        );
        self.eval_protocol(&body)
    }

    pub fn storage_get(&mut self, kind: &str, key: &str) -> Result<Value> {
        let store = storage_expr(kind)?;
        let key_js = serde_json::to_string(key).unwrap();
        self.eval_protocol(&format!(
            "return {{ok:true, value: {store}.getItem({key_js})}};"
        ))
    }

    pub fn storage_set(&mut self, kind: &str, key: &str, value: &str) -> Result<()> {
        let store = storage_expr(kind)?;
        let key_js = serde_json::to_string(key).unwrap();
        let value_js = serde_json::to_string(value).unwrap();
        self.eval_protocol(&format!(
            "{store}.setItem({key_js}, {value_js}); \
             return {{ok:true, value:null}};"
        ))?;
        Ok(())
    }

    pub fn storage_remove(&mut self, kind: &str, key: &str) -> Result<()> {
        let store = storage_expr(kind)?;
        let key_js = serde_json::to_string(key).unwrap();
        self.eval_protocol(&format!(
            "{store}.removeItem({key_js}); return {{ok:true, value:null}};"
        ))?;
        Ok(())
    }

    pub fn storage_clear(&mut self, kind: &str) -> Result<()> {
        let store = storage_expr(kind)?;
        self.eval_protocol(&format!(
            "{store}.clear(); return {{ok:true, value:null}};"
        ))?;
        Ok(())
    }

    /// Fetch download bytes for an `a[download]` request: through
    /// the session HTTP client (cookies, proxy, SSRF guard) for
    /// http/https, through the page itself for blob:/data: URLs.
    /// Interception rules and offline state are honoured for the
    /// network path; a mock rule answers with its body.
    pub async fn download_bytes(
        &mut self,
        url: &str,
    ) -> Result<(Vec<u8>, Option<String>)> {
        if let Some(data) = url.strip_prefix("data:") {
            // The engine's fetch rejects data: URLs, so decode here:
            // data:[mime][;base64],payload (percent-encoded otherwise).
            let (meta, payload) = data.split_once(',').ok_or_else(|| {
                EngineError::Navigation(format!("malformed data: URL {url}"))
            })?;
            let bytes = if meta.to_ascii_lowercase().ends_with(";base64") {
                base64_decode(payload.trim()).ok_or_else(|| {
                    EngineError::Navigation(format!(
                        "invalid base64 in data: URL {url}"
                    ))
                })?
            } else {
                percent_decode_bytes(payload)
            };
            let mime = meta
                .split(';')
                .next()
                .filter(|m| !m.is_empty())
                .unwrap_or("text/plain")
                .to_string();
            let initiator = Some(self.url());
            self.capture.record_download(
                url,
                200,
                vec![("content-type".to_string(), mime)],
                bytes.clone(),
                initiator,
            );
            return Ok((bytes, None));
        }
        if url.starts_with("blob:") {
            // The engine's fetch rejects blob: URLs too. Its
            // createObjectURL stores the blob text in
            // globalThis.__blobStore (text only: binary blobs are
            // already lossy there, an engine limit), so read it back
            // from the page that minted the URL.
            let url_js = serde_json::to_string(url).unwrap();
            let script = format!(
                "var cb = arguments[arguments.length - 1]; \
                 var store = globalThis.__blobStore || {{}}; \
                 if (!Object.prototype.hasOwnProperty.call(store, {url_js})) {{ \
                   cb({{error: 'blob URL not found in page blob store'}}); \
                 }} else {{ \
                   var bytes = new TextEncoder().encode(store[{url_js}]); \
                   var bin = ''; \
                   for (var i = 0; i < bytes.length; i += 32768) {{ \
                     bin += String.fromCharCode.apply(null, \
                       bytes.subarray(i, i + 32768)); \
                   }} \
                   cb({{b64: btoa(bin), size: bytes.length}}); \
                 }}"
            );
            let value = self
                .execute_async(&script, &json!([]), Duration::from_secs(30))
                .await?;
            if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
                return Err(EngineError::Navigation(format!(
                    "download fetch failed for {url}: {error}"
                )));
            }
            let b64 = value
                .get("b64")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let bytes = base64_decode(b64).ok_or_else(|| {
                EngineError::Internal("download base64 decode failed".into())
            })?;
            let initiator = Some(self.url());
            self.capture.record_download(
                url,
                200,
                Vec::new(),
                bytes.clone(),
                initiator,
            );
            return Ok((bytes, None));
        }
        let parsed = url::Url::parse(url).map_err(|e| {
            EngineError::InvalidArgument(format!("invalid download URL {url:?}: {e}"))
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::InvalidArgument(format!(
                "unsupported download URL scheme {:?}",
                parsed.scheme()
            )));
        }
        {
            let state = self.intercept.lock().unwrap();
            if state.offline || self.emulation.lock().unwrap().offline {
                return Err(EngineError::Navigation(
                    "download failed: session is offline (network conditions)"
                        .into(),
                ));
            }
            if let Some(rule) = state
                .rules
                .iter()
                .find(|rule| {
                    rule.matches(url, "GET", "Document")
                        || rule.matches(url, "GET", "Download")
                })
            {
                match &rule.action {
                    InterceptAction::Block { reason } => {
                        return Err(EngineError::Navigation(format!(
                            "download blocked by interception rule {}: {reason}",
                            rule.id
                        )));
                    }
                    InterceptAction::Mock { status, body, headers } => {
                        let disposition = headers
                            .iter()
                            .find(|(k, _)| {
                                k.eq_ignore_ascii_case("content-disposition")
                            })
                            .map(|(_, v)| v.clone());
                        let (status, headers, body) =
                            (*status, headers.clone(), body.clone());
                        drop(state);
                        let initiator = Some(self.url());
                        self.capture.record_download(
                            url, status, headers, body.clone(), initiator,
                        );
                        return Ok((body, disposition));
                    }
                    InterceptAction::Redirect { url: target } => {
                        let target = target.clone();
                        drop(state);
                        return Box::pin(self.download_bytes(&target)).await;
                    }
                    _ => {}
                }
            }
        }
        // Through the page transport with callbacks so the
        // download lands in capture as a Download exchange with
        // real wire headers (round 5h), like every other request.
        let initiator = url::Url::parse(&self.url()).unwrap_or_else(|_| parsed.clone());
        let request = obscura_net::ResourceRequest::subresource(
            obscura_net::ResourceType::Download,
            &initiator,
        );
        let callbacks = self.inner.callbacks().clone();
        let response = self
            .inner
            .http_client
            .fetch_resource_with_callbacks(&parsed, request, Some(&callbacks))
            .await
            .map_err(|e| {
                EngineError::Navigation(format!("download failed for {url}: {e}"))
            })?;
        if response.status >= 400 {
            return Err(EngineError::Navigation(format!(
                "download failed for {url}: HTTP {}",
                response.status
            )));
        }
        let disposition = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
            .map(|(_, v)| v.clone());
        Ok((response.body, disposition))
    }

    // -- cookies --------------------------------------------------------

    fn current_host(&mut self) -> Option<String> {
        url::Url::parse(&self.url())
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
    }

    /// Cookies visible to the current page URL (domain + path match),
    /// per W3C. On about:blank there is no cookie scope: empty list.
    pub fn cookies(&mut self) -> Vec<Cookie> {
        let current = self.url();
        let Ok(parsed) = url::Url::parse(&current) else {
            return Vec::new();
        };
        let Some(host) = parsed.host_str().map(|h| h.to_lowercase()) else {
            return Vec::new();
        };
        let path = parsed.path().to_string();
        let partition = obscura_net::site_key(&parsed);
        self.inner
            .context
            .cookie_jar
            .get_all_cookies()
            .into_iter()
            .filter(|c| {
                !c.partitioned
                    || c.partition_key.as_deref() == Some(partition.as_str())
            })
            .map(Cookie::from)
            .filter(|c| {
                let domain = c.domain.trim_start_matches('.').to_lowercase();
                (host == domain || host.ends_with(&format!(".{domain}")))
                    && path.starts_with(&c.path)
            })
            .collect()
    }

    pub fn add_cookie(&mut self, cookie: &Cookie) -> Result<()> {
        if cookie.partitioned
            && (!cookie.secure
                || !cookie.same_site.as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("none")))
        {
            return Err(EngineError::InvalidArgument(
                "partitioned (CHIPS) cookies require Secure and \
                 SameSite=None"
                    .into(),
            ));
        }
        if let Some(same_site) = &cookie.same_site {
            match same_site.to_lowercase().as_str() {
                "lax" | "strict" => {}
                "none" => {
                    if !cookie.secure {
                        return Err(EngineError::InvalidArgument(
                            "SameSite=None requires Secure (RFC 6265bis); \
                             the engine jar would reject the cookie"
                                .into(),
                        ));
                    }
                }
                other => {
                    return Err(EngineError::InvalidArgument(format!(
                        "invalid sameSite {other:?} (Lax, Strict, or None)"
                    )));
                }
            }
        }
        let current = self.url();
        let parsed = url::Url::parse(&current).map_err(|_| {
            EngineError::InvalidArgument("cannot set cookie: no page loaded".into())
        })?;
        let host = parsed.host_str().ok_or_else(|| {
            EngineError::InvalidArgument(
                "cannot set cookie on about:blank; navigate to a page first".into(),
            )
        })?;
        if !cookie.domain.is_empty() {
            let domain = cookie.domain.trim_start_matches('.').to_lowercase();
            let host_l = host.to_lowercase();
            if host_l != domain && !host_l.ends_with(&format!(".{domain}")) {
                return Err(EngineError::InvalidArgument(format!(
                    "invalid cookie domain: cookie domain {:?} does not match \
                     current host {host:?}",
                    cookie.domain
                )));
            }
        }
        let mut header = format!("{}={}", cookie.name, cookie.value);
        if !cookie.path.is_empty() {
            header.push_str(&format!("; Path={}", cookie.path));
        }
        if !cookie.domain.is_empty() {
            header.push_str(&format!("; Domain={}", cookie.domain));
        }
        if cookie.secure {
            header.push_str("; Secure");
        }
        if cookie.http_only {
            header.push_str("; HttpOnly");
        }
        if let Some(expiry) = cookie.expiry {
            let now = now_unix_ms() as i64 / 1000;
            header.push_str(&format!("; Max-Age={}", (expiry - now).max(0)));
        }
        if let Some(same_site) = &cookie.same_site {
            header.push_str(&format!("; SameSite={same_site}"));
        }
        if cookie.partitioned {
            header.push_str("; Partitioned");
        }
        // Partition key = current page site, which set_cookie
        // derives from the URL for a Partitioned cookie.
        self.inner.context.cookie_jar.set_cookie(&header, &parsed);
        Ok(())
    }

    pub fn delete_cookie(&mut self, name: &str) {
        // Delete by the cookie's own domain (a parent-domain cookie
        // is not stored under the current host name).
        let domains: Vec<String> = self
            .cookies()
            .into_iter()
            .filter(|c| c.name == name)
            .map(|c| c.domain)
            .collect();
        if domains.is_empty() {
            let host = self.current_host().unwrap_or_default();
            self.inner.context.cookie_jar.delete_cookie(name, &host);
        }
        for domain in domains {
            self.inner.context.cookie_jar.delete_cookie(name, &domain);
        }
    }

    /// W3C delete-all: every cookie visible to the current page.
    /// Cookies for other domains in the same session jar survive.
    pub fn delete_all_cookies(&mut self) {
        let visible: Vec<(String, String)> = self
            .cookies()
            .into_iter()
            .map(|c| (c.name, c.domain))
            .collect();
        for (name, domain) in visible {
            self.inner.context.cookie_jar.delete_cookie(&name, &domain);
        }
    }
}

/// Header map type re-exported for capture consumers.
pub type HeaderMap = HashMap<String, String>;


/// Minimal base64 encoder for file-upload specs (avoids a dependency
/// in this crate for one call site).
fn storage_expr(kind: &str) -> Result<&'static str> {
    match kind {
        "local" => Ok("window.localStorage"),
        "session" => Ok("window.sessionStorage"),
        other => Err(EngineError::InvalidArgument(format!(
            "storage kind {other:?} must be \"local\" or \"session\""
        ))),
    }
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = if bytes[i] == b'%' && i + 2 < bytes.len() {
            match (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                (Some(hi), Some(lo)) => Some((hi * 16 + lo) as u8),
                _ => None,
            }
        } else {
            None
        };
        if let Some(byte) = hex {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some((byte - b'A') as u32),
            b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
            b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 {
            return None;
        }
        let mut acc: u32 = 0;
        let mut count = 0;
        for &byte in chunk {
            if byte == b'=' {
                break;
            }
            acc = (acc << 6) | value(byte)?;
            count += 1;
        }
        if count < 2 {
            return None;
        }
        acc <<= 6 * (4 - count);
        out.push((acc >> 16) as u8);
        if count > 2 {
            out.push((acc >> 8) as u8);
        }
        if count > 3 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn guess_mime_type(path: &str) -> &'static str {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "zip" => "application/zip",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

/// Validate a W3C actions payload and align its input sources into
/// ticks (the i-th action of every source runs in tick i). Each tick
/// action is a flat JSON object the JS executor consumes:
/// `{sourceType, sourceId, pointerType?, type, ...}` with element
/// origins resolved to `originElement` ids.
fn actions_to_ticks(payload: &Value) -> Result<Vec<Vec<Value>>> {
    let sources = payload
        .get("actions")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            EngineError::InvalidArgument(
                "actions payload requires an \"actions\" array".into(),
            )
        })?;
    let mut per_source: Vec<Vec<Value>> = Vec::new();
    for source in sources {
        let source_type = source
            .get("type")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                EngineError::InvalidArgument(
                    "each action source requires a \"type\"".into(),
                )
            })?;
        if !["pointer", "key", "wheel", "none"].contains(&source_type) {
            return Err(EngineError::InvalidArgument(format!(
                "unsupported action source type {source_type:?}"
            )));
        }
        let source_id = source
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or(source_type)
            .to_string();
        let pointer_type = source
            .get("parameters")
            .and_then(|p| p.get("pointerType"))
            .and_then(|v| v.as_str())
            .unwrap_or("mouse");
        if source_type == "pointer"
            && !["mouse", "pen", "touch"].contains(&pointer_type)
        {
            return Err(EngineError::InvalidArgument(format!(
                "unsupported pointerType {pointer_type:?}"
            )));
        }
        let actions = source
            .get("actions")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                EngineError::InvalidArgument(format!(
                    "action source {source_id:?} requires an \"actions\" array"
                ))
            })?;
        let mut converted = Vec::new();
        for action in actions {
            converted.push(convert_action(
                source_type,
                &source_id,
                pointer_type,
                action,
            )?);
        }
        per_source.push(converted);
    }
    let tick_count = per_source.iter().map(|s| s.len()).max().unwrap_or(0);
    let mut ticks = Vec::with_capacity(tick_count);
    for i in 0..tick_count {
        let mut tick = Vec::new();
        for source in &per_source {
            if let Some(action) = source.get(i) {
                tick.push(action.clone());
            }
        }
        ticks.push(tick);
    }
    Ok(ticks)
}

fn convert_action(
    source_type: &str,
    source_id: &str,
    pointer_type: &str,
    action: &Value,
) -> Result<Value> {
    let action_type = action
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            EngineError::InvalidArgument("each action requires a \"type\"".into())
        })?;
    let valid: &[&str] = match source_type {
        "pointer" => &[
            "pointerMove",
            "pointerDown",
            "pointerUp",
            "pointerCancel",
            "pause",
        ],
        "key" => &["keyDown", "keyUp", "pause"],
        "wheel" => &["scroll", "pause"],
        _ => &["pause"],
    };
    if !valid.contains(&action_type) {
        return Err(EngineError::InvalidArgument(format!(
            "action type {action_type:?} is not valid for a {source_type} source"
        )));
    }
    let number = |key: &str| -> f64 {
        action.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0)
    };
    let mut out = json!({
        "sourceType": source_type,
        "sourceId": source_id,
        "type": action_type,
    });
    if source_type == "pointer" {
        out["pointerType"] = json!(pointer_type);
        for key in [
            "width",
            "height",
            "pressure",
            "tangentialPressure",
            "tiltX",
            "tiltY",
            "twist",
            "altitudeAngle",
            "azimuthAngle",
        ] {
            if let Some(value) = action.get(key).and_then(|v| v.as_f64()) {
                out[key] = json!(value);
            }
        }
    }
    match action_type {
        "pause" => {
            out["duration"] = json!(action
                .get("duration")
                .and_then(|v| v.as_u64())
                .unwrap_or(0));
        }
        "pointerMove" => {
            out["x"] = json!(number("x"));
            out["y"] = json!(number("y"));
            out["duration"] = json!(action
                .get("duration")
                .and_then(|v| v.as_u64())
                .unwrap_or(0));
            match action.get("origin") {
                None => out["origin"] = json!("viewport"),
                Some(Value::String(origin)) => {
                    if origin != "viewport" && origin != "pointer" {
                        return Err(EngineError::InvalidArgument(format!(
                            "unsupported pointerMove origin {origin:?}"
                        )));
                    }
                    out["origin"] = json!(origin);
                }
                Some(Value::Object(map)) => {
                    let id = map
                        .get(ELEMENT_KEY)
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            EngineError::InvalidArgument(
                                "pointerMove origin element reference is malformed"
                                    .into(),
                            )
                        })?;
                    out["origin"] = json!("element");
                    out["originElement"] = json!(id);
                }
                Some(_) => {
                    return Err(EngineError::InvalidArgument(
                        "pointerMove origin must be \"viewport\", \"pointer\", \
                         or an element reference"
                            .into(),
                    ))
                }
            }
        }
        "pointerDown" | "pointerUp" => {
            let button = action.get("button").and_then(|v| v.as_u64()).unwrap_or(0);
            if button > 4 {
                return Err(EngineError::InvalidArgument(format!(
                    "pointer button {button} is out of range (0-4)"
                )));
            }
            out["button"] = json!(button);
        }
        "keyDown" | "keyUp" => {
            let value = action
                .get("value")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    EngineError::InvalidArgument(
                        "key actions require a string \"value\"".into(),
                    )
                })?;
            // A key value is one grapheme cluster, which may
            // span several code points (combining marks, ZWJ
            // emoji). The driver validates the cluster; the
            // engine only rejects an empty value here.
            if value.is_empty() {
                return Err(EngineError::InvalidArgument(
                    "key action value must not be empty".into(),
                ));
            }
            out["value"] = json!(value);
        }
        "scroll" => {
            out["x"] = json!(number("x"));
            out["y"] = json!(number("y"));
            out["deltaX"] = json!(number("deltaX"));
            out["deltaY"] = json!(number("deltaY"));
            if let Some(duration) = action.get("duration").and_then(|v| v.as_f64()) {
                out["duration"] = json!(duration);
            }
            if let Some(map) = action.get("origin").and_then(|v| v.as_object()) {
                if let Some(id) = map.get(ELEMENT_KEY).and_then(|v| v.as_str()) {
                    out["originElement"] = json!(id);
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

/// CSS selector validation (L6). The engine's selector parser
/// never throws — an invalid selector silently matches nothing,
/// which would surface as "no such element" instead of W3C
/// "invalid selector". This validates the grammar shapes real
/// clients send: identifiers, class/id, attribute selectors
/// (operators + modifiers), pseudo-classes/elements (known
/// names, functional argument shapes for nth-*/not/is/has/
/// where/lang/dir), combinators, namespaces and escapes.
/// Unknown pseudo names and malformed arguments are invalid,
/// as in a browser.
pub fn validate_css_selector(selector: &str) -> Result<()> {
    let trimmed = selector.trim();
    let invalid = |why: &str| {
        Err(EngineError::InvalidSelector(format!(
            "invalid CSS selector {selector:?}: {why}"
        )))
    };
    if trimmed.is_empty() {
        return invalid("empty selector");
    }
    // Balance + quote/escape sanity first.
    let chars: Vec<char> = trimmed.chars().collect();
    let mut brackets = 0i32;
    let mut parens = 0i32;
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' {
            // Escape must have a following char; a hex escape is
            // up to 6 hex digits + optional whitespace.
            if i + 1 >= chars.len() {
                return invalid("dangling escape");
            }
            i += 2;
            continue;
        }
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '[' => brackets += 1,
                ']' => brackets -= 1,
                '(' => parens += 1,
                ')' => parens -= 1,
                _ => {}
            },
        }
        if brackets < 0 || parens < 0 {
            return invalid("unbalanced brackets");
        }
        i += 1;
    }
    if quote.is_some() || brackets != 0 || parens != 0 {
        return invalid("unbalanced brackets or quotes");
    }
    // Split top-level comma list (outside []/()/quotes).
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let (mut depth_b, mut depth_p) = (0i32, 0i32);
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in trimmed.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote.is_none() {
            current.push(ch);
            escaped = true;
            continue;
        }
        match quote {
            Some(q) => {
                current.push(ch);
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    current.push(ch);
                }
                '[' => {
                    depth_b += 1;
                    current.push(ch);
                }
                ']' => {
                    depth_b -= 1;
                    current.push(ch);
                }
                '(' => {
                    depth_p += 1;
                    current.push(ch);
                }
                ')' => {
                    depth_p -= 1;
                    current.push(ch);
                }
                ',' if depth_b == 0 && depth_p == 0 => {
                    parts.push(std::mem::take(&mut current));
                }
                _ => current.push(ch),
            },
        }
    }
    parts.push(current);
    for part in &parts {
        validate_complex_selector(part.trim()).map_err(|why| {
            EngineError::InvalidSelector(format!(
                "invalid CSS selector {selector:?}: {why}"
            ))
        })?;
    }
    Ok(())
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || (ch as u32) >= 0x80
}
fn is_ident_char(ch: char) -> bool {
    is_ident_start(ch) || ch.is_ascii_digit() || ch == '-'
}

/// Read a CSS identifier at `pos`; returns (name, next_pos).
fn read_ident(chars: &[char], mut pos: usize) -> std::result::Result<(String, usize), String> {
    let mut name = String::new();
    if pos < chars.len() && chars[pos] == '-' {
        name.push('-');
        pos += 1;
    }
    if pos >= chars.len() {
        return Err("expected identifier".into());
    }
    if chars[pos] == '\\' {
        // Escaped first char is always acceptable here.
        if pos + 1 >= chars.len() {
            return Err("dangling escape".into());
        }
        name.push(chars[pos + 1]);
        pos += 2;
    } else if is_ident_start(chars[pos]) {
        name.push(chars[pos]);
        pos += 1;
    } else {
        return Err(format!("expected identifier, found {:?}", chars[pos]));
    }
    while pos < chars.len() {
        let ch = chars[pos];
        if ch == '\\' {
            if pos + 1 >= chars.len() {
                return Err("dangling escape".into());
            }
            name.push(chars[pos + 1]);
            pos += 2;
        } else if is_ident_char(ch) {
            name.push(ch);
            pos += 1;
        } else {
            break;
        }
    }
    Ok((name, pos))
}

const KNOWN_PSEUDO_CLASSES: &[&str] = &[
    "active", "any-link", "autofill", "blank", "checked", "current",
    "default", "defined", "dir", "disabled", "empty", "enabled",
    "first", "first-child", "first-of-type", "focus", "focus-visible",
    "focus-within", "fullscreen", "future", "has", "host", "host-context",
    "hover", "in-range", "indeterminate", "invalid", "is", "lang",
    "last-child", "last-of-type", "left", "link", "local-link",
    "modal", "not", "nth-child", "nth-col", "nth-last-child",
    "nth-last-col", "nth-last-of-type", "nth-of-type", "only-child",
    "only-of-type", "open", "optional", "out-of-range", "past",
    "paused", "picture-in-picture", "placeholder-shown", "playing",
    "popover-open", "read-only", "read-write", "required", "right",
    "root", "scope", "seeking", "target", "target-within", "user-invalid",
    "user-valid", "valid", "visited", "where",
];
const KNOWN_PSEUDO_ELEMENTS: &[&str] = &[
    "after", "backdrop", "before", "cue", "cue-region", "details-content",
    "file-selector-button", "first-letter", "first-line", "grammar-error",
    "highlight", "marker", "part", "placeholder", "selection", "slotted",
    "spelling-error", "target-text", "view-transition",
    "view-transition-group", "view-transition-image-pair",
    "view-transition-new", "view-transition-old",
];
const FUNCTIONAL_PSEUDO: &[&str] = &[
    "dir", "has", "host", "host-context", "is", "lang", "not",
    "nth-child", "nth-col", "nth-last-child", "nth-last-col",
    "nth-last-of-type", "nth-of-type",
];

fn validate_nth_argument(arg: &str) -> std::result::Result<(), String> {
    let arg = arg.trim().to_lowercase();
    // Optional "of <selector-list>" suffix.
    let (anb, of_part) = match arg.split_once(" of ") {
        Some((a, b)) => (a.trim().to_string(), Some(b.trim().to_string())),
        None => (arg.clone(), None),
    };
    if let Some(list) = of_part {
        validate_css_selector(&list).map_err(|e| e.to_string())?;
    }
    if anb == "odd" || anb == "even" {
        return Ok(());
    }
    let compact: String = anb.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.parse::<i64>().is_ok() {
        return Ok(());
    }
    // An+B forms: [+-]?(\d*)n([+-]\d+)?
    let Some(n_pos) = compact.find('n') else {
        return Err(format!("invalid nth argument {arg:?}"));
    };
    let (a_part, b_part) = compact.split_at(n_pos);
    let b_part = &b_part[1..];
    let a_ok = matches!(a_part, "" | "+" | "-")
        || a_part
            .trim_start_matches(['+', '-'])
            .chars()
            .all(|c| c.is_ascii_digit())
            && !a_part.trim_start_matches(['+', '-']).is_empty();
    let b_ok = b_part.is_empty()
        || ((b_part.starts_with('+') || b_part.starts_with('-'))
            && b_part[1..].chars().all(|c| c.is_ascii_digit())
            && b_part.len() > 1);
    if a_ok && b_ok {
        Ok(())
    } else {
        Err(format!("invalid nth argument {arg:?}"))
    }
}

fn validate_attribute_selector(inner: &str) -> std::result::Result<(), String> {
    let chars: Vec<char> = inner.trim().chars().collect();
    if chars.is_empty() {
        return Err("empty attribute selector".into());
    }
    let mut pos = 0usize;
    // Optional namespace: ident| or *| or |
    if chars[pos] == '*' && chars.get(pos + 1) == Some(&'|') {
        pos += 2;
    } else if chars[pos] == '|' {
        pos += 1;
    } else if let Ok((_, next)) = read_ident(&chars, pos) {
        if chars.get(next) == Some(&'|') && chars.get(next + 1) != Some(&'=') {
            pos = next + 2;
        }
    }
    let (_, next) = read_ident(&chars, pos)
        .map_err(|_| "attribute selector needs an attribute name".to_string())?;
    pos = next;
    while pos < chars.len() && chars[pos].is_whitespace() {
        pos += 1;
    }
    if pos == chars.len() {
        return Ok(());
    }
    // Operator
    let op_len = if chars[pos] == '=' {
        1
    } else if matches!(chars[pos], '~' | '|' | '^' | '$' | '*')
        && chars.get(pos + 1) == Some(&'=')
    {
        2
    } else {
        return Err(format!(
            "invalid attribute operator near {:?}",
            chars[pos..].iter().collect::<String>()
        ));
    };
    pos += op_len;
    while pos < chars.len() && chars[pos].is_whitespace() {
        pos += 1;
    }
    if pos >= chars.len() {
        return Err("attribute selector missing value".into());
    }
    if chars[pos] == '"' || chars[pos] == '\'' {
        let q = chars[pos];
        pos += 1;
        while pos < chars.len() && chars[pos] != q {
            pos += 1;
        }
        if pos >= chars.len() {
            return Err("unterminated attribute string".into());
        }
        pos += 1;
    } else {
        let (_, next) = read_ident(&chars, pos)
            .map_err(|_| "attribute value must be an identifier or string".to_string())?;
        pos = next;
    }
    while pos < chars.len() && chars[pos].is_whitespace() {
        pos += 1;
    }
    if pos == chars.len() {
        return Ok(());
    }
    // Case modifier i/s
    let (modifier, next) = read_ident(&chars, pos)
        .map_err(|_| "invalid attribute modifier".to_string())?;
    if modifier != "i" && modifier != "s" {
        return Err(format!("invalid attribute modifier {modifier:?}"));
    }
    pos = next;
    while pos < chars.len() && chars[pos].is_whitespace() {
        pos += 1;
    }
    if pos != chars.len() {
        return Err("trailing characters in attribute selector".into());
    }
    Ok(())
}

fn validate_complex_selector(part: &str) -> std::result::Result<(), String> {
    if part.is_empty() {
        return Err("empty selector in list".into());
    }
    let chars: Vec<char> = part.chars().collect();
    let mut pos = 0usize;
    let mut need_compound = true;
    let mut saw_compound = false;
    while pos < chars.len() {
        // Skip whitespace (descendant combinator when between compounds).
        let mut had_space = false;
        while pos < chars.len() && chars[pos].is_whitespace() {
            pos += 1;
            had_space = true;
        }
        if pos >= chars.len() {
            break;
        }
        let ch = chars[pos];
        if matches!(ch, '>' | '+' | '~') {
            if need_compound {
                return Err(format!("combinator {ch:?} without a left-hand selector"));
            }
            need_compound = true;
            pos += 1;
            continue;
        }
        if !need_compound && !had_space {
            return Err(format!("unexpected character {ch:?}"));
        }
        // One compound selector: sequence of simple selectors.
        let compound_start = pos;
        let mut simples = 0usize;
        while pos < chars.len() {
            let ch = chars[pos];
            if ch.is_whitespace() || matches!(ch, '>' | '+' | '~' | ',') {
                break;
            }
            match ch {
                '*' => {
                    pos += 1;
                    if chars.get(pos) == Some(&'|') {
                        // *|name or *|*
                        pos += 1;
                        if chars.get(pos) == Some(&'*') {
                            pos += 1;
                        } else {
                            let (_, next) = read_ident(&chars, pos)?;
                            pos = next;
                        }
                    }
                    simples += 1;
                }
                '.' | '#' => {
                    let kind = if ch == '.' { "class" } else { "id" };
                    let (_, next) = read_ident(&chars, pos + 1)
                        .map_err(|_| format!("{kind} selector needs a name"))?;
                    pos = next;
                    simples += 1;
                }
                '[' => {
                    // Find matching ] outside quotes.
                    let mut depth = 0i32;
                    let mut quote: Option<char> = None;
                    let mut end = None;
                    let mut scan = pos;
                    while scan < chars.len() {
                        let c = chars[scan];
                        match quote {
                            Some(q) => {
                                if c == q {
                                    quote = None;
                                }
                            }
                            None => match c {
                                '"' | '\'' => quote = Some(c),
                                '[' => depth += 1,
                                ']' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        end = Some(scan);
                                        break;
                                    }
                                }
                                _ => {}
                            },
                        }
                        scan += 1;
                    }
                    let end = end.ok_or("unclosed attribute selector")?;
                    let inner: String = chars[pos + 1..end].iter().collect();
                    validate_attribute_selector(&inner)?;
                    pos = end + 1;
                    simples += 1;
                }
                ':' => {
                    let is_element = chars.get(pos + 1) == Some(&':');
                    let name_start = pos + if is_element { 2 } else { 1 };
                    // Vendor-prefixed pseudo names are accepted.
                    let (name, next) = read_ident(&chars, name_start)
                        .map_err(|_| "pseudo selector needs a name".to_string())?;
                    let lower = name.to_lowercase();
                    let vendor = lower.starts_with("-webkit-")
                        || lower.starts_with("-moz-")
                        || lower.starts_with("-ms-");
                    if is_element {
                        if !vendor && !KNOWN_PSEUDO_ELEMENTS.contains(&lower.as_str()) {
                            return Err(format!("unknown pseudo-element ::{lower}"));
                        }
                    } else if !vendor
                        && !KNOWN_PSEUDO_CLASSES.contains(&lower.as_str())
                        && !KNOWN_PSEUDO_ELEMENTS.contains(&lower.as_str())
                    {
                        return Err(format!("unknown pseudo-class :{lower}"));
                    }
                    pos = next;
                    if chars.get(pos) == Some(&'(') {
                        // Functional pseudo: extract balanced argument.
                        let mut depth = 0i32;
                        let mut quote: Option<char> = None;
                        let mut end = None;
                        let mut scan = pos;
                        while scan < chars.len() {
                            let c = chars[scan];
                            match quote {
                                Some(q) => {
                                    if c == q {
                                        quote = None;
                                    }
                                }
                                None => match c {
                                    '"' | '\'' => quote = Some(c),
                                    '(' => depth += 1,
                                    ')' => {
                                        depth -= 1;
                                        if depth == 0 {
                                            end = Some(scan);
                                            break;
                                        }
                                    }
                                    _ => {}
                                },
                            }
                            scan += 1;
                        }
                        let end = end.ok_or("unclosed pseudo-class argument")?;
                        let arg: String =
                            chars[pos + 1..end].iter().collect();
                        if arg.trim().is_empty() {
                            return Err(format!(":{lower}() needs an argument"));
                        }
                        if lower.starts_with("nth-") {
                            validate_nth_argument(&arg)?;
                        } else if matches!(lower.as_str(), "not" | "is" | "where" | "has") {
                            // Relative selectors for :has may start
                            // with a combinator.
                            let inner = arg.trim();
                            let inner = inner
                                .strip_prefix(['>', '+', '~'])
                                .map(|rest| rest.trim())
                                .unwrap_or(inner);
                            validate_css_selector(inner)
                                .map_err(|e| e.to_string())?;
                        } else if lower == "lang" || lower == "dir" {
                            let value = arg.trim().trim_matches(['"', '\'']);
                            if value.is_empty()
                                || !value
                                    .chars()
                                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
                            {
                                return Err(format!(
                                    "invalid :{lower}() argument {arg:?}"
                                ));
                            }
                        }
                        pos = end + 1;
                    } else if FUNCTIONAL_PSEUDO.contains(&lower.as_str()) {
                        return Err(format!(":{lower} requires an argument"));
                    }
                    simples += 1;
                }
                '|' => {
                    // |name (no namespace)
                    let (_, next) = read_ident(&chars, pos + 1)?;
                    pos = next;
                    simples += 1;
                }
                _ if is_ident_start(ch) || ch == '-' || ch == '\\' => {
                    let (_, next) = read_ident(&chars, pos)?;
                    pos = next;
                    if chars.get(pos) == Some(&'|')
                        && chars.get(pos + 1) != Some(&'=')
                    {
                        // ns|name or ns|*
                        pos += 1;
                        if chars.get(pos) == Some(&'*') {
                            pos += 1;
                        } else {
                            let (_, next) = read_ident(&chars, pos)?;
                            pos = next;
                        }
                    }
                    simples += 1;
                }
                _ => {
                    return Err(format!(
                        "unexpected character {ch:?} in selector"
                    ));
                }
            }
        }
        if simples == 0 || pos == compound_start {
            return Err("expected a selector".into());
        }
        saw_compound = true;
        need_compound = false;
    }
    if !saw_compound {
        return Err("empty selector".into());
    }
    if need_compound {
        return Err("dangling combinator".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_validation_accepts_real_selectors() {
        for ok in [
            "div", ".box", "#id", "div > p.item", "a[href='/js']",
            "ul li:nth-child(2)", "input[name='a..b']", "*",
            "div, span", "label + input", "li:nth-child(2n+1)",
            "li:nth-last-child(-n+3)", "p:not(.a, #b)",
            "div:has(> img)", "a[href^='https' i]", "[data-x|=en]",
            "input:enabled", "p::first-line", "*|div", "svg|a",
            ":root", "div:where(.a) span", "li:nth-child(odd)",
            "a[href]", "[ns|attr='v']", ".-dashed", ".a\\:b",
        ] {
            assert!(validate_css_selector(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn css_validation_rejects_broken_selectors() {
        for bad in ["", "[[[", "[unclosed", "div >> p", "..box", "div,",
                    "> div", "div >", "a[href='x", "div:bogus-pseudo",
                    "p::bogus-element", "li:nth-child(2x+1)",
                    "li:nth-child()", "li:nth-child(n+)",
                    "a[href!=x]", "a[href='x' q]", "a[]", ".", "#",
                    "div..a", "div > > p", ":not()", ":not(div >> p)",
                    "div,", ",div", "div +", "[=x]", "a[href==x]",
                    ":lang()", "div\\", "123div", ".123"] {
            assert!(validate_css_selector(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn script_args_convert_element_refs() {
        let args = json!([{"element-6066-11e4-a52e-4f735466cecf": "el-3"},
                          "text", 42, [true, null]]);
        let js = Page::args_to_js(&args).unwrap();
        assert!(js.contains(r#"__rapidon_get("el-3")"#), "{js}");
        assert!(js.contains(r#""text""#), "{js}");
    }
    #[test]
    fn script_args_convert_shadow_refs() {
        let args = json!([{"shadow-6066-11e4-a52e-4f735466cecf": "shadow-1"}]);
        let js = Page::args_to_js(&args).unwrap();
        assert!(js.contains(r#"__rapidon_get_shadow("shadow-1")"#), "{js}");
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hello upload"), "aGVsbG8gdXBsb2Fk");
    }

    #[test]
    fn actions_align_into_ticks() {
        let payload = json!({"actions": [
            {"type": "pointer", "id": "mouse",
             "parameters": {"pointerType": "mouse"},
             "actions": [
                 {"type": "pointerMove", "origin": "viewport", "x": 10, "y": 20},
                 {"type": "pointerDown", "button": 0},
                 {"type": "pointerUp", "button": 0}]},
            {"type": "key", "id": "keys",
             "actions": [
                 {"type": "keyDown", "value": "a"},
                 {"type": "keyUp", "value": "a"}]},
            {"type": "none", "id": "wait",
             "actions": [{"type": "pause", "duration": 100}]}
        ]});
        let ticks = actions_to_ticks(&payload).unwrap();
        assert_eq!(ticks.len(), 3);
        assert_eq!(ticks[0].len(), 3);
        assert_eq!(ticks[0][0]["type"], "pointerMove");
        assert_eq!(ticks[0][1]["type"], "keyDown");
        assert_eq!(ticks[2].len(), 1);
        assert_eq!(ticks[2][0]["type"], "pointerUp");
    }

    #[test]
    fn actions_element_origin_and_validation() {
        let payload = json!({"actions": [
            {"type": "pointer", "id": "mouse", "actions": [
                {"type": "pointerMove",
                 "origin": {"element-6066-11e4-a52e-4f735466cecf": "el-7"},
                 "x": 5, "y": -3}]}
        ]});
        let ticks = actions_to_ticks(&payload).unwrap();
        assert_eq!(ticks[0][0]["originElement"], "el-7");
        assert_eq!(ticks[0][0]["x"], 5.0);

        for bad in [
            json!({}),
            json!({"actions": [{"type": "gamepad", "id": "g", "actions": []}]}),
            json!({"actions": [{"type": "key", "id": "k", "actions": [
                {"type": "keyDown", "value": "ab"}]}]}),
            json!({"actions": [{"type": "pointer", "id": "p", "actions": [
                {"type": "pointerDown", "button": 9}]}]}),
            json!({"actions": [{"type": "pointer", "id": "p", "actions": [
                {"type": "keyDown", "value": "a"}]}]}),
            json!({"actions": [{"type": "pointer", "id": "p",
                "parameters": {"pointerType": "stylus"}, "actions": []}]}),
        ] {
            assert!(actions_to_ticks(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn preload_script_carries_prompt_behavior() {
        let script = preload_script("accept and notify", &EmulationState::default());
        assert!(script.contains("accept and notify"));
        assert!(script.contains("__rapidon_dialogs"));
        assert!(script.contains("__rapidon_window_opens"));
    }

    #[test]
    fn preload_script_carries_emulation_snapshot() {
        let mut emulation = EmulationState::default();
        emulation.locale = Some("ar-SA".to_string());
        emulation.timezone = Some("Asia/Riyadh".to_string());
        emulation.offline = true;
        let script = preload_script("dismiss", &emulation);
        assert!(script.contains("\"locale\":\"ar-SA\""));
        assert!(script.contains("\"timezone\":\"Asia/Riyadh\""));
        assert!(script.contains("__rapidon_apply_emulation"));
        assert!(script.contains("__rapidon_suppress_activation"));
        assert!(!script.contains("__RAPIDON_EMULATION__"));
        assert!(!script.contains("__RAPIDON_BEHAVIOR__"));
    }

    #[test]
    fn locale_and_timezone_validation() {
        assert!(validate_locale("ar-SA").is_ok());
        assert!(validate_locale("en").is_ok());
        assert!(validate_locale("zh-Hant-TW").is_ok());
        assert!(validate_locale("").is_err());
        assert!(validate_locale("ar_SA").is_err());
        assert!(validate_locale("-SA").is_err());
        assert!(validate_timezone("Asia/Riyadh").is_ok());
        assert!(validate_timezone("UTC").is_ok());
        assert!(validate_timezone("America/New_York").is_ok());
        // Structural check only; ICU (validate_intl) is the authority
        // that rejects unknown zone names at set/session time.
        assert!(validate_timezone("Asia/Riyadh!").is_err());
        assert!(validate_timezone("/Asia/Riyadh").is_err());
        assert!(validate_timezone("Asia/Riyadh ").is_err());
    }

    #[test]
    fn permission_validation() {
        assert!(validate_permission("geolocation", "granted").is_ok());
        assert!(validate_permission("clipboard-read", "denied").is_ok());
        assert!(validate_permission("bogus", "granted").is_err());
        assert!(validate_permission("geolocation", "maybe").is_err());
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("*/api/items", "http://x.test/api/items"));
        assert!(glob_match("*items*", "http://x.test/api/items?page=2"));
        assert!(glob_match("/api/items", "http://x.test/api/items"));
        assert!(!glob_match("*/api/items", "http://x.test/api/users"));
        assert!(glob_match("*", "http://x.test/anything"));
        assert!(!glob_match("*/api/*", "http://x.test/other/items"));
    }

    #[test]
    fn intercept_rule_matching() {
        let rule = InterceptRule {
            id: "r1".to_string(),
            url_pattern: "*/api/*".to_string(),
            method: Some("POST".to_string()),
            resource_type: None,
            action: InterceptAction::Block { reason: String::new() },
        };
        assert!(rule.matches("http://x.test/api/items", "POST", "Fetch"));
        assert!(!rule.matches("http://x.test/api/items", "GET", "Fetch"));
        assert!(!rule.matches("http://x.test/page", "POST", "Document"));
        let json = rule.to_json();
        assert_eq!(json["action"], "block");
        assert_eq!(json["method"], "POST");
    }

    #[test]
    fn base64_and_percent_decoding() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        assert!(base64_decode("!!!").is_none());
        assert_eq!(percent_decode_bytes("hello%20world%21"), b"hello world!");
        assert_eq!(percent_decode_bytes("100%"), b"100%");
    }
}
