//! librapidon — stable C ABI over `rapidon-network` + `rapidon-capture`.
//!
//! The contract (ownership, threading, errors, struct versioning) is
//! documented in `include/rapidon.h`; this file implements exactly that
//! header and nothing more. The Obscura/V8 engine is deliberately not
//! linked: it would grow this library from a few MiB to tens of MiB for
//! consumers that only need HTTP + HAR.

use std::cell::RefCell;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use rapidon_capture::{client_with_capture, CaptureConfig, CaptureStore};
use rapidon_network::{
    ClientConfig, ErrorKind, Method, NetworkClient, NetworkError, ProxyConfig, Version,
};
use tokio::runtime::Runtime;

/* ------------------------------------------------------------------ */
/* Status codes (mirror rapidon.h)                                     */
/* ------------------------------------------------------------------ */

pub type RapidonStatus = i32;
pub const RAPIDON_OK: RapidonStatus = 0;
pub const RAPIDON_ERR_INVALID_ARGUMENT: RapidonStatus = 1;
pub const RAPIDON_ERR_INVALID_URL: RapidonStatus = 2;
pub const RAPIDON_ERR_INVALID_HEADER: RapidonStatus = 3;
pub const RAPIDON_ERR_INVALID_PROXY: RapidonStatus = 4;
pub const RAPIDON_ERR_TIMEOUT: RapidonStatus = 5;
pub const RAPIDON_ERR_CONNECT: RapidonStatus = 6;
pub const RAPIDON_ERR_REDIRECT: RapidonStatus = 7;
pub const RAPIDON_ERR_BODY: RapidonStatus = 8;
pub const RAPIDON_ERR_DECODE: RapidonStatus = 9;
pub const RAPIDON_ERR_JSON: RapidonStatus = 10;
pub const RAPIDON_ERR_REQUEST: RapidonStatus = 11;
pub const RAPIDON_ERR_CAPTURE_DISABLED: RapidonStatus = 12;
pub const RAPIDON_ERR_INTERNAL: RapidonStatus = 13;
pub const RAPIDON_ERR_CANCELLED: RapidonStatus = 14;
pub const RAPIDON_ERR_DNS: RapidonStatus = 15;
pub const RAPIDON_ERR_PROXY: RapidonStatus = 16;
pub const RAPIDON_ERR_TLS: RapidonStatus = 17;
pub const RAPIDON_ERR_UNSUPPORTED: RapidonStatus = 18;
pub const RAPIDON_ERR_WEBSOCKET: RapidonStatus = 19;

fn status_of(err: &NetworkError) -> RapidonStatus {
    match err.kind() {
        ErrorKind::InvalidUrl => RAPIDON_ERR_INVALID_URL,
        ErrorKind::InvalidHeader => RAPIDON_ERR_INVALID_HEADER,
        ErrorKind::InvalidProxy => RAPIDON_ERR_INVALID_PROXY,
        ErrorKind::Timeout => RAPIDON_ERR_TIMEOUT,
        ErrorKind::Connect => RAPIDON_ERR_CONNECT,
        ErrorKind::Redirect => RAPIDON_ERR_REDIRECT,
        ErrorKind::Body => RAPIDON_ERR_BODY,
        ErrorKind::Decode => RAPIDON_ERR_DECODE,
        ErrorKind::Json => RAPIDON_ERR_JSON,
        ErrorKind::Request => RAPIDON_ERR_REQUEST,
        ErrorKind::CookiesDisabled => RAPIDON_ERR_INVALID_ARGUMENT,
        ErrorKind::Cancelled => RAPIDON_ERR_CANCELLED,
        ErrorKind::Dns => RAPIDON_ERR_DNS,
        ErrorKind::Proxy => RAPIDON_ERR_PROXY,
        ErrorKind::Tls => RAPIDON_ERR_TLS,
        ErrorKind::Unsupported => RAPIDON_ERR_UNSUPPORTED,
        ErrorKind::WebSocket => RAPIDON_ERR_WEBSOCKET,
        ErrorKind::Other => RAPIDON_ERR_INTERNAL,
    }
}

/* ------------------------------------------------------------------ */
/* Thread-local last error                                             */
/* ------------------------------------------------------------------ */

thread_local! {
    static LAST_ERROR: RefCell<(RapidonStatus, CString)> =
        RefCell::new((RAPIDON_OK, CString::new("").unwrap()));
}

fn clear_error() {
    LAST_ERROR.with(|e| *e.borrow_mut() = (RAPIDON_OK, CString::new("").unwrap()));
}

fn set_error(code: RapidonStatus, message: impl Into<String>) -> RapidonStatus {
    let mut msg = message.into();
    msg.retain(|c| c != '\0');
    let cstr = CString::new(msg).unwrap_or_else(|_| CString::new("error").unwrap());
    LAST_ERROR.with(|e| *e.borrow_mut() = (code, cstr));
    code
}

fn fail<T>(code: RapidonStatus, message: impl Into<String>) -> Result<T, RapidonStatus> {
    Err(set_error(code, message))
}

/// Run `f`, converting any panic into RAPIDON_ERR_INTERNAL so nothing
/// unwinds across the C boundary.
fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            set_error(RAPIDON_ERR_INTERNAL, "internal error: panic in librapidon");
            fallback
        }
    }
}

/* ------------------------------------------------------------------ */
/* Poison-tolerant locking + live-handle registry (crash audit)        */
/*                                                                     */
/* A panic while a lock is held poisons it; a later `.unwrap()` on    */
/* that lock would panic again — and inside `Drop` (InflightGuard) a   */
/* panic during unwinding aborts the whole process. Every lock in     */
/* this file therefore recovers the guard from a poisoned lock: the   */
/* data behind these locks (counters, handle sets, the log callback)  */
/* stays consistent even if a holder panicked.                        */
/*                                                                     */
/* The registries record every live client/response/HAR-string        */
/* pointer this library handed out. Entry points validate handles     */
/* against them instead of dereferencing blindly, so a stale handle   */
/* (use-after-destroy) returns RAPIDON_ERR_INVALID_ARGUMENT and a     */
/* double destroy / double string_free is a no-op instead of a        */
/* double-free. A fabricated pointer that was never handed out is     */
/* rejected the same way. (A pointer value recycled by the allocator  */
/* for a *new* live handle is indistinguishable from that handle —    */
/* inherent to any C ABI — but the common stale-handle cases are      */
/* contained.)                                                        */
/* ------------------------------------------------------------------ */

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_lock<T>(lock_: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock_.read().unwrap_or_else(|e| e.into_inner())
}

fn write_lock<T>(lock_: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock_.write().unwrap_or_else(|e| e.into_inner())
}

use std::collections::HashSet;

static LIVE_CLIENTS: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
static LIVE_RESPONSES: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
static LIVE_STRINGS: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

fn registry(
    cell: &'static Mutex<Option<HashSet<usize>>>,
) -> std::sync::MutexGuard<'static, Option<HashSet<usize>>> {
    let mut guard = lock(cell);
    if guard.is_none() {
        *guard = Some(HashSet::new());
    }
    guard
}

fn register(cell: &'static Mutex<Option<HashSet<usize>>>, ptr: usize) {
    registry(cell).as_mut().unwrap().insert(ptr);
}

/// Remove `ptr` from the live set; true only for the first remover,
/// which is what makes double-destroy a no-op.
fn unregister(cell: &'static Mutex<Option<HashSet<usize>>>, ptr: usize) -> bool {
    ptr != 0 && registry(cell).as_mut().unwrap().remove(&ptr)
}

/// Sanity caps for caller-declared array/buffer sizes. Without them a
/// bogus `header_count`/`body_len` makes `slice::from_raw_parts` +
/// copy read out of bounds or abort on a giant allocation; with them
/// it is a plain RAPIDON_ERR_INVALID_ARGUMENT. Both caps are far
/// above any legitimate HTTP request this client sends.
const MAX_HEADER_COUNT: usize = 8192;
const MAX_BODY_LEN: usize = 1 << 30; // 1 GiB

/* ------------------------------------------------------------------ */
/* Logging: tracing events + optional C log callback                   */
/* ------------------------------------------------------------------ */

pub const RAPIDON_LOG_ERROR: i32 = 1;
pub const RAPIDON_LOG_WARN: i32 = 2;
pub const RAPIDON_LOG_INFO: i32 = 3;
pub const RAPIDON_LOG_DEBUG: i32 = 4;

pub type RapidonLogCallback =
    Option<unsafe extern "C" fn(*mut std::ffi::c_void, i32, *const c_char)>;

// user_data is stored as usize so the global is Send/Sync; the caller
// contract (rapidon.h) requires it to stay valid while registered.
static LOG_CALLBACK: RwLock<Option<(RapidonLogCallback, usize)>> = RwLock::new(None);

fn log_event(level: i32, message: &str) {
    match level {
        RAPIDON_LOG_ERROR => tracing::error!("{message}"),
        RAPIDON_LOG_WARN => tracing::warn!("{message}"),
        RAPIDON_LOG_DEBUG => tracing::debug!("{message}"),
        _ => tracing::info!("{message}"),
    }
    let registered = *read_lock(&LOG_CALLBACK);
    if let Some((Some(cb), user_data)) = registered {
        if let Ok(cstr) = CString::new(message.replace('\0', "")) {
            // A panicking/throwing C callback must not unwind into Rust.
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                cb(user_data as *mut std::ffi::c_void, level, cstr.as_ptr())
            }));
        }
    }
}

#[no_mangle]
pub extern "C" fn rapidon_set_log_callback(
    callback: RapidonLogCallback,
    user_data: *mut std::ffi::c_void,
) {
    guard((), || {
        *write_lock(&LOG_CALLBACK) =
            callback.map(|cb| (Some(cb), user_data as usize));
    });
}

/* ------------------------------------------------------------------ */
/* C struct mirrors (layout must match rapidon.h exactly)              */
/* ------------------------------------------------------------------ */

#[repr(C)]
pub struct RapidonClientOptions {
    pub struct_size: u32,
    pub proxy_url: *const c_char,
    pub user_agent: *const c_char,
    pub timeout_ms: u64,
    pub connect_timeout_ms: u64,
    pub redirect_limit: i32,
    pub enable_cookies: u8,
    pub enable_capture: u8,
    pub compression: u8,
    pub reserved: u8,
    pub capture_max_entries: usize,
    pub capture_max_body_bytes: usize,
}

#[repr(C)]
pub struct RapidonHeader {
    pub name: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
pub struct RapidonRequest {
    pub struct_size: u32,
    pub method: *const c_char,
    pub url: *const c_char,
    pub headers: *const RapidonHeader,
    pub header_count: usize,
    pub body: *const u8,
    pub body_len: usize,
    pub content_type: *const c_char,
    pub timeout_ms: u64,
}

fn default_options() -> RapidonClientOptions {
    RapidonClientOptions {
        struct_size: std::mem::size_of::<RapidonClientOptions>() as u32,
        proxy_url: ptr::null(),
        user_agent: ptr::null(),
        timeout_ms: 30_000,
        connect_timeout_ms: 10_000,
        redirect_limit: -1,
        enable_cookies: 1,
        enable_capture: 0,
        compression: 1,
        reserved: 0,
        capture_max_entries: 10_000,
        capture_max_body_bytes: 1024 * 1024,
    }
}

/// Read field `T` at `offset` only if it fully fits in `struct_size`;
/// otherwise return `default`. This is what lets older/smaller caller
/// structs keep working.
unsafe fn field<T: Copy>(base: *const u8, struct_size: usize, offset: usize, default: T) -> T {
    if offset + std::mem::size_of::<T>() <= struct_size {
        ptr::read_unaligned(base.add(offset) as *const T)
    } else {
        default
    }
}

unsafe fn read_options(ptr: *const RapidonClientOptions) -> RapidonClientOptions {
    let d = default_options();
    if ptr.is_null() {
        return d;
    }
    let base = ptr as *const u8;
    let struct_size = ptr::read_unaligned(ptr::addr_of!((*ptr).struct_size)) as usize;
    macro_rules! f {
        ($name:ident) => {
            field(base, struct_size, std::mem::offset_of!(RapidonClientOptions, $name), d.$name)
        };
    }
    RapidonClientOptions {
        struct_size: struct_size as u32,
        proxy_url: f!(proxy_url),
        user_agent: f!(user_agent),
        timeout_ms: f!(timeout_ms),
        connect_timeout_ms: f!(connect_timeout_ms),
        redirect_limit: f!(redirect_limit),
        enable_cookies: f!(enable_cookies),
        enable_capture: f!(enable_capture),
        compression: f!(compression),
        reserved: f!(reserved),
        capture_max_entries: f!(capture_max_entries),
        capture_max_body_bytes: f!(capture_max_body_bytes),
    }
}

unsafe fn read_request(ptr: *const RapidonRequest) -> Result<RapidonRequest, RapidonStatus> {
    if ptr.is_null() {
        return fail(RAPIDON_ERR_INVALID_ARGUMENT, "request is NULL");
    }
    let base = ptr as *const u8;
    let struct_size = ptr::read_unaligned(ptr::addr_of!((*ptr).struct_size)) as usize;
    // method + url are required: the struct must at least cover them.
    let need = std::mem::offset_of!(RapidonRequest, url) + std::mem::size_of::<*const c_char>();
    if struct_size < need {
        return fail(
            RAPIDON_ERR_INVALID_ARGUMENT,
            format!("request struct_size {struct_size} too small (need at least {need}); call rapidon_request_init()"),
        );
    }
    macro_rules! f {
        ($name:ident, $default:expr) => {
            field(base, struct_size, std::mem::offset_of!(RapidonRequest, $name), $default)
        };
    }
    Ok(RapidonRequest {
        struct_size: struct_size as u32,
        method: f!(method, ptr::null()),
        url: f!(url, ptr::null()),
        headers: f!(headers, ptr::null()),
        header_count: f!(header_count, 0),
        body: f!(body, ptr::null()),
        body_len: f!(body_len, 0),
        content_type: f!(content_type, ptr::null()),
        timeout_ms: f!(timeout_ms, 0),
    })
}

/* ------------------------------------------------------------------ */
/* Handles                                                             */
/* ------------------------------------------------------------------ */

/// In-flight request tracking for graceful shutdown: every sync and
/// async send holds a guard; `rapidon_client_shutdown()` waits on the
/// condvar until the count reaches zero (or its timeout expires).
pub struct Inflight {
    count: Mutex<usize>,
    drained: Condvar,
}

impl Inflight {
    fn new() -> Arc<Self> {
        Arc::new(Self { count: Mutex::new(0), drained: Condvar::new() })
    }
    fn begin(self: &Arc<Self>) -> InflightGuard {
        *lock(&self.count) += 1;
        InflightGuard(self.clone())
    }
    fn count(&self) -> usize {
        *lock(&self.count)
    }
    /// Wait until no requests are in flight. `None` = wait forever.
    fn wait_drained(&self, timeout: Option<Duration>) -> bool {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut count = lock(&self.count);
        while *count > 0 {
            match deadline {
                None => count = self.drained.wait(count).unwrap_or_else(|e| e.into_inner()),
                Some(d) => {
                    let remaining = d.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return false;
                    }
                    let (c, t) = self.drained.wait_timeout(count, remaining).unwrap_or_else(|e| e.into_inner());
                    count = c;
                    if t.timed_out() && *count > 0 {
                        return false;
                    }
                }
            }
        }
        true
    }
}

struct InflightGuard(Arc<Inflight>);
impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut count = lock(&self.0.count);
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.0.drained.notify_all();
        }
    }
}

pub struct RapidonClient {
    inner: NetworkClient,
    capture: Option<Arc<CaptureStore>>,
    inflight: Arc<Inflight>,
}

pub struct RapidonResponse {
    status: u16,
    url: CString,
    http_version: CString,
    headers: Vec<(CString, CString)>,
    body: Vec<u8>,
}

/// Validate `client` against the live registry and run `f` on it
/// while holding the registry lock. `f` must be quick and non-blocking
/// (clone the `Arc`s / begin an in-flight guard, then release): the
/// lock is what makes validate-then-clone atomic against a concurrent
/// `rapidon_client_destroy`, which unregisters before waiting for
/// in-flight work and freeing. A stale/fabricated handle is an
/// INVALID_ARGUMENT error, never a dereference.
fn with_client<T>(
    client: *mut RapidonClient,
    f: impl FnOnce(&RapidonClient) -> T,
) -> Result<T, RapidonStatus> {
    if client.is_null() {
        return fail(RAPIDON_ERR_INVALID_ARGUMENT, "client is NULL");
    }
    let reg = registry(&LIVE_CLIENTS);
    if !reg.as_ref().unwrap().contains(&(client as usize)) {
        return fail(
            RAPIDON_ERR_INVALID_ARGUMENT,
            "client handle is not a live rapidon client (already destroyed?)",
        );
    }
    Ok(f(unsafe { &*client }))
}

/// Same validation for responses; `f` copies out what it needs (or a
/// borrowed pointer, whose lifetime stays the documented one).
fn with_response<T>(
    response: *const RapidonResponse,
    f: impl FnOnce(&RapidonResponse) -> T,
) -> Result<T, RapidonStatus> {
    if response.is_null() {
        return fail(RAPIDON_ERR_INVALID_ARGUMENT, "response is NULL");
    }
    let reg = registry(&LIVE_RESPONSES);
    if !reg.as_ref().unwrap().contains(&(response as usize)) {
        return fail(
            RAPIDON_ERR_INVALID_ARGUMENT,
            "response handle is not a live rapidon response (already destroyed?)",
        );
    }
    Ok(f(unsafe { &*response }))
}

/// Box a response, register it as live, return the raw handle.
fn into_raw_response(resp: RapidonResponse) -> *mut RapidonResponse {
    let ptr = Box::into_raw(Box::new(resp));
    register(&LIVE_RESPONSES, ptr as usize);
    ptr
}

/* ------------------------------------------------------------------ */
/* Helpers                                                             */
/* ------------------------------------------------------------------ */

/// Shared async runtime for the synchronous API. One per process,
/// created on first use, intentionally never shut down (documented in
/// the header via the blocking/threading contract).
fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("rapidon-ffi")
            .enable_all()
            .build()
            .expect("failed to build librapidon tokio runtime")
    })
}

unsafe fn cstr_to_string(p: *const c_char, what: &str) -> Result<Option<String>, RapidonStatus> {
    if p.is_null() {
        return Ok(None);
    }
    match CStr::from_ptr(p).to_str() {
        Ok(s) => Ok(Some(s.to_string())),
        Err(_) => fail(
            RAPIDON_ERR_INVALID_ARGUMENT,
            format!("{what} is not valid UTF-8"),
        ),
    }
}

unsafe fn required_string(p: *const c_char, what: &str) -> Result<String, RapidonStatus> {
    match cstr_to_string(p, what)? {
        Some(s) => Ok(s),
        None => fail(RAPIDON_ERR_INVALID_ARGUMENT, format!("{what} is NULL")),
    }
}

fn cstring_lossy(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_else(|_| CString::new("").unwrap())
}

fn version_string(v: Version) -> &'static str {
    match v {
        Version::HTTP_09 => "HTTP/0.9",
        Version::HTTP_10 => "HTTP/1.0",
        Version::HTTP_11 => "HTTP/1.1",
        Version::HTTP_2 => "HTTP/2.0",
        Version::HTTP_3 => "HTTP/3.0",
        _ => "",
    }
}

/* ------------------------------------------------------------------ */
/* Version / errors                                                    */
/* ------------------------------------------------------------------ */

#[no_mangle]
pub extern "C" fn rapidon_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn rapidon_abi_version() -> u32 {
    (1 << 16) | 1
}

#[no_mangle]
pub extern "C" fn rapidon_status_string(status: RapidonStatus) -> *const c_char {
    let s: &'static [u8] = match status {
        RAPIDON_OK => b"RAPIDON_OK\0",
        RAPIDON_ERR_INVALID_ARGUMENT => b"RAPIDON_ERR_INVALID_ARGUMENT\0",
        RAPIDON_ERR_INVALID_URL => b"RAPIDON_ERR_INVALID_URL\0",
        RAPIDON_ERR_INVALID_HEADER => b"RAPIDON_ERR_INVALID_HEADER\0",
        RAPIDON_ERR_INVALID_PROXY => b"RAPIDON_ERR_INVALID_PROXY\0",
        RAPIDON_ERR_TIMEOUT => b"RAPIDON_ERR_TIMEOUT\0",
        RAPIDON_ERR_CONNECT => b"RAPIDON_ERR_CONNECT\0",
        RAPIDON_ERR_REDIRECT => b"RAPIDON_ERR_REDIRECT\0",
        RAPIDON_ERR_BODY => b"RAPIDON_ERR_BODY\0",
        RAPIDON_ERR_DECODE => b"RAPIDON_ERR_DECODE\0",
        RAPIDON_ERR_JSON => b"RAPIDON_ERR_JSON\0",
        RAPIDON_ERR_REQUEST => b"RAPIDON_ERR_REQUEST\0",
        RAPIDON_ERR_CAPTURE_DISABLED => b"RAPIDON_ERR_CAPTURE_DISABLED\0",
        RAPIDON_ERR_INTERNAL => b"RAPIDON_ERR_INTERNAL\0",
        RAPIDON_ERR_CANCELLED => b"RAPIDON_ERR_CANCELLED\0",
        RAPIDON_ERR_DNS => b"RAPIDON_ERR_DNS\0",
        RAPIDON_ERR_PROXY => b"RAPIDON_ERR_PROXY\0",
        RAPIDON_ERR_TLS => b"RAPIDON_ERR_TLS\0",
        RAPIDON_ERR_UNSUPPORTED => b"RAPIDON_ERR_UNSUPPORTED\0",
        RAPIDON_ERR_WEBSOCKET => b"RAPIDON_ERR_WEBSOCKET\0",
        _ => b"RAPIDON_ERR_UNKNOWN\0",
    };
    s.as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn rapidon_last_error() -> *const c_char {
    // The pointer stays valid until the next rapidon_* call on this
    // thread replaces the thread-local CString (documented contract).
    LAST_ERROR.with(|e| e.borrow().1.as_ptr())
}

#[no_mangle]
pub extern "C" fn rapidon_last_error_code() -> RapidonStatus {
    LAST_ERROR.with(|e| e.borrow().0)
}

#[no_mangle]
pub extern "C" fn rapidon_string_free(s: *mut c_char) {
    if !s.is_null() {
        guard((), || {
            // Only strings this library handed out (export_har) are
            // freed; a double free or a foreign/borrowed pointer is a
            // no-op instead of heap corruption.
            if unregister(&LIVE_STRINGS, s as usize) {
                unsafe { drop(CString::from_raw(s)) };
            }
        });
    }
}

/* ------------------------------------------------------------------ */
/* Client                                                              */
/* ------------------------------------------------------------------ */

#[no_mangle]
pub extern "C" fn rapidon_client_options_init(options: *mut RapidonClientOptions) {
    if !options.is_null() {
        guard((), || unsafe {
            ptr::write(options, default_options());
        });
    }
}

#[no_mangle]
pub extern "C" fn rapidon_client_create(
    options: *const RapidonClientOptions,
    out_client: *mut *mut RapidonClient,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        if out_client.is_null() {
            return set_error(RAPIDON_ERR_INVALID_ARGUMENT, "out_client is NULL");
        }
        unsafe { *out_client = ptr::null_mut() };
        match create_client(options) {
            Ok(client) => {
                let ptr = Box::into_raw(Box::new(client));
                register(&LIVE_CLIENTS, ptr as usize);
                unsafe { *out_client = ptr };
                RAPIDON_OK
            }
            Err(code) => code,
        }
    })
}

fn create_client(options: *const RapidonClientOptions) -> Result<RapidonClient, RapidonStatus> {
    let opts = unsafe { read_options(options) };
    let mut config = ClientConfig::default();
    config.timeout = (opts.timeout_ms > 0).then(|| Duration::from_millis(opts.timeout_ms));
    config.connect_timeout =
        (opts.connect_timeout_ms > 0).then(|| Duration::from_millis(opts.connect_timeout_ms));
    config.redirect_limit = match opts.redirect_limit {
        -1 => None,
        n if n >= 0 => Some(n as usize),
        n => {
            return fail(
                RAPIDON_ERR_INVALID_ARGUMENT,
                format!("redirect_limit {n} invalid (expected -1, 0 or positive)"),
            )
        }
    };
    config.enable_cookies = opts.enable_cookies != 0;
    config.compression = opts.compression != 0;
    if let Some(ua) = unsafe { cstr_to_string(opts.user_agent, "user_agent")? } {
        config.user_agent = Some(ua);
    }
    if let Some(proxy_url) = unsafe { cstr_to_string(opts.proxy_url, "proxy_url")? } {
        config.proxy = Some(ProxyConfig::new(proxy_url).map_err(|e| {
            set_error(RAPIDON_ERR_INVALID_PROXY, e.to_string())
        })?);
    }

    if opts.enable_capture != 0 {
        let capture_config = CaptureConfig {
            max_entries: opts.capture_max_entries,
            max_body_bytes: (opts.capture_max_body_bytes > 0)
                .then_some(opts.capture_max_body_bytes),
            ..CaptureConfig::default()
        };
        let store = Arc::new(CaptureStore::new(capture_config));
        let inner = client_with_capture(config, store.clone())
            .map_err(|e| set_error(status_of(&e), e.to_string()))?;
        log_event(RAPIDON_LOG_INFO, "rapidon client created (capture enabled)");
        Ok(RapidonClient {
            inner,
            capture: Some(store),
            inflight: Inflight::new(),
        })
    } else {
        let inner = NetworkClient::new(config)
            .map_err(|e| set_error(status_of(&e), e.to_string()))?;
        log_event(RAPIDON_LOG_INFO, "rapidon client created");
        Ok(RapidonClient {
            inner,
            capture: None,
            inflight: Inflight::new(),
        })
    }
}

#[no_mangle]
pub extern "C" fn rapidon_client_destroy(client: *mut RapidonClient) {
    if !client.is_null() {
        guard((), || {
            // Unregister first: a second destroy (or a racing one) is
            // a no-op, and new calls on the stale handle fail cleanly
            // instead of touching freed memory. Calls that already
            // validated hold an in-flight guard, waited on below.
            if !unregister(&LIVE_CLIENTS, client as usize) {
                return;
            }
            // Graceful: wait for in-flight async requests to finish
            // (their callbacks run before this returns, because the
            // in-flight guard is released before the callback fires).
            // Call rapidon_client_shutdown() first for a bounded wait.
            let inflight = unsafe { (*client).inflight.clone() };
            inflight.wait_drained(None);
            unsafe { drop(Box::from_raw(client)) };
        });
    }
}

/// Number of requests currently in flight on this client (sync sends
/// executing on other threads + async sends not yet completed).
#[no_mangle]
pub extern "C" fn rapidon_client_inflight_count(
    client: *mut RapidonClient,
    out_count: *mut usize,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        if out_count.is_null() {
            return set_error(RAPIDON_ERR_INVALID_ARGUMENT, "out_count is NULL");
        }
        match with_client(client, |c| c.inflight.clone()) {
            Ok(inflight) => {
                unsafe { *out_count = inflight.count() };
                RAPIDON_OK
            }
            Err(code) => code,
        }
    })
}

/// Graceful shutdown: block until in-flight requests drain or
/// `timeout_ms` expires (0 = wait forever). Returns RAPIDON_OK when
/// drained, RAPIDON_ERR_TIMEOUT otherwise. Does not destroy the
/// client and does not reject new requests; pair with destroy.
#[no_mangle]
pub extern "C" fn rapidon_client_shutdown(
    client: *mut RapidonClient,
    timeout_ms: u64,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        let inflight = match with_client(client, |c| c.inflight.clone()) {
            Ok(inflight) => inflight,
            Err(code) => return code,
        };
        let timeout = (timeout_ms > 0).then(|| Duration::from_millis(timeout_ms));
        if inflight.wait_drained(timeout) {
            log_event(RAPIDON_LOG_INFO, "rapidon client shutdown: drained");
            RAPIDON_OK
        } else {
            set_error(
                RAPIDON_ERR_TIMEOUT,
                format!("shutdown timed out with {} request(s) still in flight", inflight.count()),
            )
        }
    })
}

#[no_mangle]
pub extern "C" fn rapidon_client_set_cookie(
    client: *mut RapidonClient,
    url: *const c_char,
    cookie: *const c_char,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        let inner = match with_client(client, |c| c.inner.clone()) {
            Ok(inner) => inner,
            Err(code) => return code,
        };
        let url = match unsafe { required_string(url, "url") } {
            Ok(v) => v,
            Err(c) => return c,
        };
        let cookie = match unsafe { required_string(cookie, "cookie") } {
            Ok(v) => v,
            Err(c) => return c,
        };
        match inner.set_cookie(&url, &cookie) {
            Ok(()) => RAPIDON_OK,
            Err(e) => set_error(status_of(&e), e.to_string()),
        }
    })
}

/* ------------------------------------------------------------------ */
/* Requests                                                            */
/* ------------------------------------------------------------------ */

#[no_mangle]
pub extern "C" fn rapidon_request_init(request: *mut RapidonRequest) {
    if !request.is_null() {
        guard((), || unsafe {
            ptr::write(
                request,
                RapidonRequest {
                    struct_size: std::mem::size_of::<RapidonRequest>() as u32,
                    method: b"GET\0".as_ptr() as *const c_char,
                    url: ptr::null(),
                    headers: ptr::null(),
                    header_count: 0,
                    body: ptr::null(),
                    body_len: 0,
                    content_type: ptr::null(),
                    timeout_ms: 0,
                },
            );
        });
    }
}

/// Deep-copied request: the async API copies everything before
/// returning, so the caller may free/reuse its buffers immediately.
struct OwnedRequest {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    content_type: Option<String>,
    timeout_ms: u64,
}

fn own_request(request: &RapidonRequest) -> Result<OwnedRequest, RapidonStatus> {
    let method = unsafe { required_string(request.method, "method")? };
    Method::from_bytes(method.as_bytes()).map_err(|_| {
        set_error(
            RAPIDON_ERR_INVALID_ARGUMENT,
            format!("invalid HTTP method {method:?}"),
        )
    })?;
    let url = unsafe { required_string(request.url, "url")? };
    if request.header_count > MAX_HEADER_COUNT {
        return fail(
            RAPIDON_ERR_INVALID_ARGUMENT,
            format!(
                "header_count {} exceeds the {MAX_HEADER_COUNT} limit",
                request.header_count
            ),
        );
    }
    if request.body_len > MAX_BODY_LEN {
        return fail(
            RAPIDON_ERR_INVALID_ARGUMENT,
            format!(
                "body_len {} exceeds the {MAX_BODY_LEN}-byte limit",
                request.body_len
            ),
        );
    }
    let mut headers = Vec::new();
    if request.header_count > 0 {
        if request.headers.is_null() {
            return fail(
                RAPIDON_ERR_INVALID_ARGUMENT,
                "headers is NULL but header_count > 0",
            );
        }
        let raw = unsafe { std::slice::from_raw_parts(request.headers, request.header_count) };
        for (i, h) in raw.iter().enumerate() {
            headers.push((
                unsafe { required_string(h.name, &format!("headers[{i}].name"))? },
                unsafe { required_string(h.value, &format!("headers[{i}].value"))? },
            ));
        }
    }
    let content_type = unsafe { cstr_to_string(request.content_type, "content_type")? };
    let body = if !request.body.is_null() || request.body_len > 0 {
        if request.body.is_null() {
            return fail(RAPIDON_ERR_INVALID_ARGUMENT, "body is NULL but body_len > 0");
        }
        Some(unsafe { std::slice::from_raw_parts(request.body, request.body_len) }.to_vec())
    } else {
        None
    };
    Ok(OwnedRequest { method, url, headers, body, content_type, timeout_ms: request.timeout_ms })
}

/// The one execution core shared by sync and async sends. Errors are
/// returned as (status, message) instead of touching the thread-local
/// last-error, because async completion runs on a runtime thread.
async fn execute_owned(
    client: NetworkClient,
    req: OwnedRequest,
) -> Result<RapidonResponse, (RapidonStatus, String)> {
    let method = Method::from_bytes(req.method.as_bytes())
        .map_err(|_| (RAPIDON_ERR_INVALID_ARGUMENT, format!("invalid HTTP method {:?}", req.method)))?;
    let mut builder = client.request(method, req.url);
    for (name, value) in req.headers {
        builder = builder.header(name, value);
    }
    if let Some(ct) = req.content_type {
        builder = builder.header("content-type", ct);
    }
    if let Some(body) = req.body {
        builder = builder.body(body);
    }
    if req.timeout_ms > 0 {
        builder = builder.timeout(Duration::from_millis(req.timeout_ms));
    }
    let resp = builder
        .send_buffered()
        .await
        .map_err(|e| (status_of(&e), e.to_string()))?;
    let status = resp.status().as_u16();
    let url = resp.url().to_string();
    let http_version = version_string(resp.version());
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let body = resp.bytes().await.map_err(|e| (status_of(&e), e.to_string()))?;
    Ok(RapidonResponse {
        status,
        url: cstring_lossy(&url),
        http_version: cstring_lossy(http_version),
        headers: headers
            .into_iter()
            .map(|(k, v)| (cstring_lossy(&k), cstring_lossy(&v)))
            .collect(),
        body: body.to_vec(),
    })
}

fn send_impl(
    client: *mut RapidonClient,
    request: &RapidonRequest,
) -> Result<RapidonResponse, RapidonStatus> {
    let owned = own_request(request)?;
    // Validate + clone + begin in-flight atomically w.r.t. destroy.
    let (inner, _guard) = with_client(client, |c| {
        (c.inner.clone(), c.inflight.begin())
    })?;
    log_event(RAPIDON_LOG_DEBUG, &format!("rapidon send {} {}", owned.method, owned.url));
    match runtime().block_on(execute_owned(inner, owned)) {
        Ok(resp) => {
            log_event(RAPIDON_LOG_DEBUG, &format!("rapidon send complete: HTTP {}", resp.status));
            Ok(resp)
        }
        Err((code, message)) => {
            log_event(RAPIDON_LOG_WARN, &format!("rapidon send failed: {message}"));
            fail(code, message)
        }
    }
}

fn send_entry(
    client: *mut RapidonClient,
    request: &RapidonRequest,
    out_response: *mut *mut RapidonResponse,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        if out_response.is_null() {
            return set_error(RAPIDON_ERR_INVALID_ARGUMENT, "out_response is NULL");
        }
        unsafe { *out_response = ptr::null_mut() };
        match send_impl(client, request) {
            Ok(resp) => {
                unsafe { *out_response = into_raw_response(resp) };
                RAPIDON_OK
            }
            Err(code) => code,
        }
    })
}

#[no_mangle]
pub extern "C" fn rapidon_client_send(
    client: *mut RapidonClient,
    request: *const RapidonRequest,
    out_response: *mut *mut RapidonResponse,
) -> RapidonStatus {
    // Read (copy) the request struct first, honouring struct_size.
    let copied = guard(Err(RAPIDON_ERR_INTERNAL), || {
        clear_error();
        unsafe { read_request(request) }
    });
    match copied {
        Ok(req) => send_entry(client, &req, out_response),
        Err(code) => {
            if !out_response.is_null() {
                unsafe { *out_response = ptr::null_mut() };
            }
            code
        }
    }
}

#[no_mangle]
pub extern "C" fn rapidon_client_get(
    client: *mut RapidonClient,
    url: *const c_char,
    out_response: *mut *mut RapidonResponse,
) -> RapidonStatus {
    let req = RapidonRequest {
        struct_size: std::mem::size_of::<RapidonRequest>() as u32,
        method: b"GET\0".as_ptr() as *const c_char,
        url,
        headers: ptr::null(),
        header_count: 0,
        body: ptr::null(),
        body_len: 0,
        content_type: ptr::null(),
        timeout_ms: 0,
    };
    send_entry(client, &req, out_response)
}

#[no_mangle]
pub extern "C" fn rapidon_client_post(
    client: *mut RapidonClient,
    url: *const c_char,
    body: *const u8,
    body_len: usize,
    content_type: *const c_char,
    out_response: *mut *mut RapidonResponse,
) -> RapidonStatus {
    let req = RapidonRequest {
        struct_size: std::mem::size_of::<RapidonRequest>() as u32,
        method: b"POST\0".as_ptr() as *const c_char,
        url,
        headers: ptr::null(),
        header_count: 0,
        body,
        body_len,
        content_type,
        timeout_ms: 0,
    };
    send_entry(client, &req, out_response)
}

/* ------------------------------------------------------------------ */
/* Async requests (callback completion, ABI 1.1)                       */
/* ------------------------------------------------------------------ */

/// Completion callback: invoked exactly once, on a librapidon runtime
/// worker thread (never the calling thread). On RAPIDON_OK the
/// response is owned by the callback recipient (destroy it); on
/// failure response is NULL and error_message is borrowed, valid
/// only during the callback. The callback must not throw/longjmp.
pub type RapidonResponseCallback = Option<
    unsafe extern "C" fn(
        *mut std::ffi::c_void,
        RapidonStatus,
        *mut RapidonResponse,
        *const c_char,
    ),
>;

/// Queue a request and return immediately. The request (method, URL,
/// headers, body) is deep-copied before returning, so caller buffers
/// may be freed at once. Validation errors (NULL client/request/
/// callback, bad method/UTF-8) return synchronously and the callback
/// is NOT invoked; transport results always arrive via the callback.
/// The client may be destroyed while requests are in flight: destroy
/// waits gracefully for them (callbacks run first).
#[no_mangle]
pub extern "C" fn rapidon_client_send_async(
    client: *mut RapidonClient,
    request: *const RapidonRequest,
    callback: RapidonResponseCallback,
    user_data: *mut std::ffi::c_void,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        let Some(callback) = callback else {
            return set_error(RAPIDON_ERR_INVALID_ARGUMENT, "callback is NULL");
        };
        let copied = match unsafe { read_request(request) } {
            Ok(r) => r,
            Err(code) => return code,
        };
        let owned = match own_request(&copied) {
            Ok(o) => o,
            Err(code) => return code,
        };
        let (inner, guard_inflight) =
            match with_client(client, |c| (c.inner.clone(), c.inflight.begin())) {
                Ok(pair) => pair,
                Err(code) => return code,
            };
        log_event(
            RAPIDON_LOG_DEBUG,
            &format!("rapidon async send queued {} {}", owned.method, owned.url),
        );
        let user_data = user_data as usize;
        // Bounded completion channel (capacity 1): the executor task
        // hands its single result to the dispatcher task, which fires
        // the C callback. No unbounded queue exists in this path.
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<Result<RapidonResponse, (RapidonStatus, String)>>(1);
        runtime().spawn(async move {
            let result = execute_owned(inner, owned).await;
            let _ = tx.send(result).await;
        });
        runtime().spawn(async move {
            let result = rx.recv().await.unwrap_or_else(|| {
                Err((RAPIDON_ERR_INTERNAL, "async executor dropped".to_string()))
            });
            // Release the in-flight slot BEFORE the callback so a
            // callback that destroys/shuts down the client cannot
            // deadlock waiting for itself.
            drop(guard_inflight);
            let (status, response, message) = match result {
                Ok(resp) => (RAPIDON_OK, into_raw_response(resp), String::new()),
                Err((code, msg)) => (code, ptr::null_mut(), msg),
            };
            if status != RAPIDON_OK {
                log_event(RAPIDON_LOG_WARN, &format!("rapidon async send failed: {message}"));
            }
            let c_message = cstring_lossy(&message);
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                callback(
                    user_data as *mut std::ffi::c_void,
                    status,
                    response,
                    c_message.as_ptr(),
                )
            }));
        });
        RAPIDON_OK
    })
}

/// Convenience async GET; same contract as rapidon_client_send_async.
#[no_mangle]
pub extern "C" fn rapidon_client_get_async(
    client: *mut RapidonClient,
    url: *const c_char,
    callback: RapidonResponseCallback,
    user_data: *mut std::ffi::c_void,
) -> RapidonStatus {
    let req = RapidonRequest {
        struct_size: std::mem::size_of::<RapidonRequest>() as u32,
        method: b"GET\0".as_ptr() as *const c_char,
        url,
        headers: ptr::null(),
        header_count: 0,
        body: ptr::null(),
        body_len: 0,
        content_type: ptr::null(),
        timeout_ms: 0,
    };
    rapidon_client_send_async(client, &req, callback, user_data)
}

/* ------------------------------------------------------------------ */
/* Response accessors                                                  */
/* ------------------------------------------------------------------ */

#[no_mangle]
pub extern "C" fn rapidon_response_status(response: *const RapidonResponse) -> u16 {
    guard(0, || with_response(response, |r| r.status).unwrap_or(0))
}

#[no_mangle]
pub extern "C" fn rapidon_response_url(response: *const RapidonResponse) -> *const c_char {
    guard(b"\0".as_ptr() as *const c_char, || {
        with_response(response, |r| r.url.as_ptr())
            .unwrap_or(b"\0".as_ptr() as *const c_char)
    })
}

#[no_mangle]
pub extern "C" fn rapidon_response_http_version(
    response: *const RapidonResponse,
) -> *const c_char {
    guard(b"\0".as_ptr() as *const c_char, || {
        with_response(response, |r| r.http_version.as_ptr())
            .unwrap_or(b"\0".as_ptr() as *const c_char)
    })
}

#[no_mangle]
pub extern "C" fn rapidon_response_header_count(response: *const RapidonResponse) -> usize {
    guard(0, || {
        with_response(response, |r| r.headers.len()).unwrap_or(0)
    })
}

#[no_mangle]
pub extern "C" fn rapidon_response_header_at(
    response: *const RapidonResponse,
    index: usize,
    out_name: *mut *const c_char,
    out_value: *mut *const c_char,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        let found = match with_response(response, |r| {
            r.headers
                .get(index)
                .map(|(name, value)| (name.as_ptr(), value.as_ptr()))
        }) {
            Ok(found) => found,
            Err(code) => return code,
        };
        match found {
            Some((name, value)) => {
                if !out_name.is_null() {
                    unsafe { *out_name = name };
                }
                if !out_value.is_null() {
                    unsafe { *out_value = value };
                }
                RAPIDON_OK
            }
            None => set_error(
                RAPIDON_ERR_INVALID_ARGUMENT,
                format!("header index {index} out of range"),
            ),
        }
    })
}

#[no_mangle]
pub extern "C" fn rapidon_response_header_get(
    response: *const RapidonResponse,
    name: *const c_char,
) -> *const c_char {
    if response.is_null() || name.is_null() {
        return ptr::null();
    }
    guard(ptr::null(), || {
        let name = match unsafe { CStr::from_ptr(name) }.to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return ptr::null(),
        };
        with_response(response, |r| {
            r.headers
                .iter()
                .find(|(k, _)| k.to_bytes().eq_ignore_ascii_case(name.as_bytes()))
                .map(|(_, v)| v.as_ptr())
                .unwrap_or(ptr::null())
        })
        .unwrap_or(ptr::null())
    })
}

#[no_mangle]
pub extern "C" fn rapidon_response_body(
    response: *const RapidonResponse,
    out_data: *mut *const u8,
    out_len: *mut usize,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        let (data, len) = match with_response(response, |r| {
            (r.body.as_ptr(), r.body.len())
        }) {
            Ok(pair) => pair,
            Err(code) => return code,
        };
        if !out_data.is_null() {
            unsafe { *out_data = data };
        }
        if !out_len.is_null() {
            unsafe { *out_len = len };
        }
        RAPIDON_OK
    })
}

#[no_mangle]
pub extern "C" fn rapidon_response_destroy(response: *mut RapidonResponse) {
    if !response.is_null() {
        guard((), || {
            // First destroy frees; a second (or a foreign pointer) is
            // a no-op instead of a double-free.
            if unregister(&LIVE_RESPONSES, response as usize) {
                unsafe { drop(Box::from_raw(response)) };
            }
        });
    }
}

/* ------------------------------------------------------------------ */
/* Capture / HAR                                                       */
/* ------------------------------------------------------------------ */

fn capture_store(
    client: *mut RapidonClient,
) -> Result<Arc<CaptureStore>, RapidonStatus> {
    match with_client(client, |c| c.capture.clone())? {
        Some(store) => Ok(store),
        None => fail(
            RAPIDON_ERR_CAPTURE_DISABLED,
            "capture is disabled for this client (set enable_capture=1 at create time)",
        ),
    }
}

#[no_mangle]
pub extern "C" fn rapidon_client_capture_count(
    client: *mut RapidonClient,
    out_count: *mut usize,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        if out_count.is_null() {
            return set_error(RAPIDON_ERR_INVALID_ARGUMENT, "out_count is NULL");
        }
        unsafe { *out_count = 0 };
        match capture_store(client) {
            Ok(store) => {
                unsafe { *out_count = store.len() };
                RAPIDON_OK
            }
            Err(code) => code,
        }
    })
}

#[no_mangle]
pub extern "C" fn rapidon_client_capture_clear(client: *mut RapidonClient) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        match capture_store(client) {
            Ok(store) => {
                store.clear();
                RAPIDON_OK
            }
            Err(code) => code,
        }
    })
}

#[no_mangle]
pub extern "C" fn rapidon_client_export_har(
    client: *mut RapidonClient,
    out_har: *mut *mut c_char,
    out_len: *mut usize,
) -> RapidonStatus {
    guard(RAPIDON_ERR_INTERNAL, || {
        clear_error();
        if out_har.is_null() {
            return set_error(RAPIDON_ERR_INVALID_ARGUMENT, "out_har is NULL");
        }
        unsafe { *out_har = ptr::null_mut() };
        if !out_len.is_null() {
            unsafe { *out_len = 0 };
        }
        match capture_store(client) {
            Ok(store) => {
                let har = store.export_har();
                let len = har.len();
                match CString::new(har) {
                    Ok(cstr) => {
                        let raw = cstr.into_raw();
                        register(&LIVE_STRINGS, raw as usize);
                        unsafe { *out_har = raw };
                        if !out_len.is_null() {
                            unsafe { *out_len = len };
                        }
                        RAPIDON_OK
                    }
                    Err(_) => set_error(
                        RAPIDON_ERR_INTERNAL,
                        "HAR document contained an interior NUL byte",
                    ),
                }
            }
            Err(code) => code,
        }
    })
}

/* ------------------------------------------------------------------ */
/* Tests (no network: ABI surface only; live HTTP is covered by the   */
/* C++ test in ../../cpp/tests against the local test server)         */
/* ------------------------------------------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_abi() {
        let v = unsafe { CStr::from_ptr(rapidon_version()) }.to_str().unwrap();
        assert_eq!(v, env!("CARGO_PKG_VERSION"));
        assert_eq!(rapidon_abi_version(), (1 << 16) | 1);
        let s = unsafe { CStr::from_ptr(rapidon_status_string(RAPIDON_ERR_TIMEOUT)) }
            .to_str()
            .unwrap();
        assert_eq!(s, "RAPIDON_ERR_TIMEOUT");
        let s = unsafe { CStr::from_ptr(rapidon_status_string(999)) }
            .to_str()
            .unwrap();
        assert_eq!(s, "RAPIDON_ERR_UNKNOWN");
    }

    #[test]
    fn options_defaults_and_null_safety() {
        let mut opts = default_options();
        opts.timeout_ms = 1;
        rapidon_client_options_init(&mut opts);
        assert_eq!(opts.timeout_ms, 30_000);
        assert_eq!(opts.redirect_limit, -1);
        assert_eq!(opts.enable_cookies, 1);
        assert_eq!(opts.enable_capture, 0);
        rapidon_client_options_init(ptr::null_mut());
        rapidon_request_init(ptr::null_mut());
        rapidon_client_destroy(ptr::null_mut());
        rapidon_response_destroy(ptr::null_mut());
        rapidon_string_free(ptr::null_mut());
        assert_eq!(rapidon_response_status(ptr::null()), 0);
        assert_eq!(rapidon_response_header_count(ptr::null()), 0);
    }

    #[test]
    fn create_destroy_and_capture_disabled() {
        let mut client: *mut RapidonClient = ptr::null_mut();
        assert_eq!(rapidon_client_create(ptr::null(), &mut client), RAPIDON_OK);
        assert!(!client.is_null());
        let mut count = 123usize;
        assert_eq!(
            rapidon_client_capture_count(client, &mut count),
            RAPIDON_ERR_CAPTURE_DISABLED
        );
        assert_eq!(count, 0);
        assert_eq!(rapidon_last_error_code(), RAPIDON_ERR_CAPTURE_DISABLED);
        let msg = unsafe { CStr::from_ptr(rapidon_last_error()) }.to_str().unwrap();
        assert!(msg.contains("capture is disabled"), "msg: {msg}");
        rapidon_client_destroy(client);
    }

    #[test]
    fn invalid_proxy_rejected_at_create() {
        let mut opts = default_options();
        let proxy = CString::new("ftp://127.0.0.1:21").unwrap();
        opts.proxy_url = proxy.as_ptr();
        let mut client: *mut RapidonClient = ptr::null_mut();
        assert_eq!(
            rapidon_client_create(&opts, &mut client),
            RAPIDON_ERR_INVALID_PROXY
        );
        assert!(client.is_null());
    }

    #[test]
    fn capture_client_exports_empty_har() {
        let mut opts = default_options();
        opts.enable_capture = 1;
        let mut client: *mut RapidonClient = ptr::null_mut();
        assert_eq!(rapidon_client_create(&opts, &mut client), RAPIDON_OK);
        let mut har: *mut c_char = ptr::null_mut();
        let mut len = 0usize;
        assert_eq!(rapidon_client_export_har(client, &mut har, &mut len), RAPIDON_OK);
        let text = unsafe { CStr::from_ptr(har) }.to_str().unwrap().to_string();
        assert_eq!(len, text.len());
        assert!(text.contains("\"version\": \"1.2\""), "har: {text}");
        rapidon_string_free(har);
        rapidon_client_destroy(client);
    }
    /// Minimal one-shot HTTP server on loopback for async tests.
    fn spawn_echo_server(delay_ms: u64) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    if delay_ms > 0 {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                    }
                    let body = b"async-ok";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(body);
                });
            }
        });
        format!("http://{addr}/health")
    }

    struct AsyncResult {
        status: RapidonStatus,
        http_status: u16,
        body: String,
        error: String,
    }

    unsafe extern "C" fn collect_callback(
        user_data: *mut std::ffi::c_void,
        status: RapidonStatus,
        response: *mut RapidonResponse,
        error_message: *const c_char,
    ) {
        let tx = Box::from_raw(user_data as *mut std::sync::mpsc::Sender<AsyncResult>);
        let (http_status, body) = if response.is_null() {
            (0, String::new())
        } else {
            let mut data: *const u8 = ptr::null();
            let mut len = 0usize;
            rapidon_response_body(response, &mut data, &mut len);
            let bytes = std::slice::from_raw_parts(data, len).to_vec();
            (rapidon_response_status(response), String::from_utf8_lossy(&bytes).into_owned())
        };
        let error = if error_message.is_null() {
            String::new()
        } else {
            CStr::from_ptr(error_message).to_str().unwrap_or("").to_string()
        };
        if !response.is_null() {
            rapidon_response_destroy(response);
        }
        let _ = tx.send(AsyncResult { status, http_status, body, error });
    }

    #[test]
    fn async_get_completes_via_callback() {
        let url = spawn_echo_server(0);
        let mut client: *mut RapidonClient = ptr::null_mut();
        assert_eq!(rapidon_client_create(ptr::null(), &mut client), RAPIDON_OK);
        let (tx, rx) = std::sync::mpsc::channel::<AsyncResult>();
        let url_c = CString::new(url).unwrap();
        assert_eq!(
            rapidon_client_get_async(
                client,
                url_c.as_ptr(),
                Some(collect_callback),
                Box::into_raw(Box::new(tx)) as *mut std::ffi::c_void,
            ),
            RAPIDON_OK
        );
        let result = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(result.status, RAPIDON_OK, "error: {}", result.error);
        assert_eq!(result.http_status, 200);
        assert_eq!(result.body, "async-ok");
        // Drained after completion; shutdown returns immediately.
        assert_eq!(rapidon_client_shutdown(client, 1000), RAPIDON_OK);
        let mut count = 99usize;
        assert_eq!(rapidon_client_inflight_count(client, &mut count), RAPIDON_OK);
        assert_eq!(count, 0);
        rapidon_client_destroy(client);
    }

    #[test]
    fn async_validation_error_is_synchronous_and_shutdown_times_out() {
        let url = spawn_echo_server(800);
        let mut client: *mut RapidonClient = ptr::null_mut();
        assert_eq!(rapidon_client_create(ptr::null(), &mut client), RAPIDON_OK);
        // NULL callback: synchronous error, nothing queued.
        let url_c = CString::new(url.clone()).unwrap();
        assert_eq!(
            rapidon_client_get_async(client, url_c.as_ptr(), None, ptr::null_mut()),
            RAPIDON_ERR_INVALID_ARGUMENT
        );
        let mut count = 99usize;
        assert_eq!(rapidon_client_inflight_count(client, &mut count), RAPIDON_OK);
        assert_eq!(count, 0);
        // Slow request: shutdown with a short timeout reports TIMEOUT,
        // then a generous shutdown drains it.
        let (tx, rx) = std::sync::mpsc::channel::<AsyncResult>();
        assert_eq!(
            rapidon_client_get_async(
                client,
                url_c.as_ptr(),
                Some(collect_callback),
                Box::into_raw(Box::new(tx)) as *mut std::ffi::c_void,
            ),
            RAPIDON_OK
        );
        assert_eq!(rapidon_client_shutdown(client, 50), RAPIDON_ERR_TIMEOUT);
        assert_eq!(rapidon_client_shutdown(client, 10_000), RAPIDON_OK);
        let result = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(result.status, RAPIDON_OK);
        rapidon_client_destroy(client);
    }

    static LOG_LINES: Mutex<Vec<(i32, String)>> = Mutex::new(Vec::new());
    unsafe extern "C" fn collect_log(
        _user_data: *mut std::ffi::c_void,
        level: i32,
        message: *const c_char,
    ) {
        let text = CStr::from_ptr(message).to_str().unwrap_or("").to_string();
        LOG_LINES.lock().unwrap().push((level, text));
    }

    #[test]
    fn log_callback_receives_events() {
        LOG_LINES.lock().unwrap().clear();
        rapidon_set_log_callback(Some(collect_log), ptr::null_mut());
        let mut client: *mut RapidonClient = ptr::null_mut();
        assert_eq!(rapidon_client_create(ptr::null(), &mut client), RAPIDON_OK);
        rapidon_client_destroy(client);
        rapidon_set_log_callback(None, ptr::null_mut());
        let lines = LOG_LINES.lock().unwrap();
        assert!(
            lines.iter().any(|(level, msg)| *level == RAPIDON_LOG_INFO
                && msg.contains("client created")),
            "lines: {lines:?}"
        );
    }

    /// Crash audit: stale handles and double destroys are contained.
    #[test]
    fn stale_handle_and_double_destroy_are_contained() {
        let mut client: *mut RapidonClient = ptr::null_mut();
        assert_eq!(rapidon_client_create(ptr::null(), &mut client), RAPIDON_OK);
        rapidon_client_destroy(client);
        rapidon_client_destroy(client); // double destroy: no-op
        // Use-after-destroy: error, not UB.
        let mut count = 0usize;
        assert_eq!(
            rapidon_client_inflight_count(client, &mut count),
            RAPIDON_ERR_INVALID_ARGUMENT
        );
        assert_eq!(
            rapidon_client_shutdown(client, 1),
            RAPIDON_ERR_INVALID_ARGUMENT
        );
        let url = CString::new("http://127.0.0.1:1/").unwrap();
        let mut resp: *mut RapidonResponse = ptr::null_mut();
        assert_eq!(
            rapidon_client_get(client, url.as_ptr(), &mut resp),
            RAPIDON_ERR_INVALID_ARGUMENT
        );
        assert!(resp.is_null());
        // Fabricated handle: rejected without dereferencing it.
        let fake = 0x1234usize as *mut RapidonClient;
        assert_eq!(
            rapidon_client_inflight_count(fake, &mut count),
            RAPIDON_ERR_INVALID_ARGUMENT
        );
        rapidon_client_destroy(fake);
        // Response double destroy + stale accessors.
        let resp = into_raw_response(RapidonResponse {
            status: 200,
            url: CString::new("http://x/").unwrap(),
            http_version: CString::new("HTTP/1.1").unwrap(),
            headers: vec![],
            body: b"hi".to_vec(),
        });
        assert_eq!(rapidon_response_status(resp), 200);
        rapidon_response_destroy(resp);
        rapidon_response_destroy(resp);
        assert_eq!(rapidon_response_status(resp), 0);
        assert_eq!(rapidon_response_header_count(resp), 0);
        let mut data: *const u8 = ptr::null();
        let mut len = 0usize;
        assert_eq!(
            rapidon_response_body(resp, &mut data, &mut len),
            RAPIDON_ERR_INVALID_ARGUMENT
        );
        // HAR string double free.
        let mut opts = default_options();
        opts.enable_capture = 1;
        let mut client2: *mut RapidonClient = ptr::null_mut();
        assert_eq!(rapidon_client_create(&opts, &mut client2), RAPIDON_OK);
        let mut har: *mut c_char = ptr::null_mut();
        assert_eq!(
            rapidon_client_export_har(client2, &mut har, ptr::null_mut()),
            RAPIDON_OK
        );
        rapidon_string_free(har);
        rapidon_string_free(har); // double free: no-op
        rapidon_string_free(0x1234usize as *mut c_char); // foreign: no-op
        rapidon_client_destroy(client2);
    }

    /// Crash audit: bogus declared sizes are rejected, not read.
    #[test]
    fn bogus_declared_sizes_are_rejected() {
        let mut client: *mut RapidonClient = ptr::null_mut();
        assert_eq!(rapidon_client_create(ptr::null(), &mut client), RAPIDON_OK);
        let url = CString::new("http://127.0.0.1:1/").unwrap();
        let mut req = RapidonRequest {
            struct_size: std::mem::size_of::<RapidonRequest>() as u32,
            method: b"GET\0".as_ptr() as *const c_char,
            url: url.as_ptr(),
            headers: ptr::null(),
            header_count: usize::MAX,
            body: ptr::null(),
            body_len: 0,
            content_type: ptr::null(),
            timeout_ms: 0,
        };
        let mut resp: *mut RapidonResponse = ptr::null_mut();
        assert_eq!(
            rapidon_client_send(client, &req, &mut resp),
            RAPIDON_ERR_INVALID_ARGUMENT
        );
        req.header_count = 0;
        req.body_len = usize::MAX;
        req.body = b"x".as_ptr();
        assert_eq!(
            rapidon_client_send(client, &req, &mut resp),
            RAPIDON_ERR_INVALID_ARGUMENT
        );
        assert!(resp.is_null());
        rapidon_client_destroy(client);
    }

}
