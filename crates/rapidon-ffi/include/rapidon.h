/*
 * rapidon.h — RAPIDON stable C ABI (librapidon), ABI version 1.1.
 *
 * Scope of this library: an HTTP client (synchronous + callback-async) (GET/POST/any method,
 * custom headers, proxy, timeouts, cookies, redirects, gzip/brotli/
 * deflate, HTTP/2 over TLS) plus optional traffic capture with HAR 1.2
 * export. It is built on rapidon-network + rapidon-capture only and
 * deliberately does NOT link the Obscura/V8 browser engine: the engine
 * driver binary is ~58 MiB (no-render) while this library stays a few
 * MiB. A browser C ABI, if wanted, belongs in a separate library so
 * HTTP-only consumers never pay for V8.
 *
 * ---------------------------------------------------------------------
 * Memory ownership rules (the whole contract — no other rules exist)
 * ---------------------------------------------------------------------
 *  - Input strings/buffers (options, request, headers, body, URLs) are
 *    BORROWED: the library copies what it needs during the call, so the
 *    caller may free/reuse them as soon as the call returns.
 *  - rapidon_client_t*  : owned by the caller, released with
 *    rapidon_client_destroy(). NULL is accepted (no-op).
 *  - rapidon_response_t*: owned by the caller, released with
 *    rapidon_response_destroy(). NULL is accepted (no-op).
 *  Handles are validated against a live-handle registry: destroying
 *  the same handle twice is a no-op, and calling the API with an
 *  already-destroyed (or never-issued) handle returns
 *  RAPIDON_ERR_INVALID_ARGUMENT instead of dereferencing freed memory.
 *  rapidon_string_free() likewise only frees strings this library
 *  issued; a double free is a no-op. (Borrowed pointers above still
 *  die with their response — the registry cannot extend lifetimes.)
 *  - Pointers returned by rapidon_response_url(),
 *    rapidon_response_http_version(), rapidon_response_header_at(),
 *    rapidon_response_header_get() and rapidon_response_body() are
 *    BORROWED from the response: valid until rapidon_response_destroy(),
 *    never freed by the caller.
 *  - The char* from rapidon_client_export_har() is OWNED by the caller
 *    and must be released with rapidon_string_free() (not free()).
 *  - rapidon_version() and rapidon_status_string() return pointers to
 *    static storage: never freed, valid for the process lifetime.
 *  - rapidon_last_error() returns a thread-local borrowed string: valid
 *    until the next rapidon_* call on the same thread. Copy it if you
 *    need it longer. It is never NULL ("" when there is no error).
 *
 * ---------------------------------------------------------------------
 * Errors
 * ---------------------------------------------------------------------
 * Every fallible function returns a rapidon_status_t. On failure the
 * output parameter (if any) is set to NULL/0 and a human-readable
 * message is available via rapidon_last_error() on the calling thread.
 * An HTTP error status (404, 500, ...) is NOT a library error: the call
 * returns RAPIDON_OK and the status is read from the response.
 * A configured proxy that cannot be reached is an error — there is
 * never a silent direct-connection fallback.
 *
 * ---------------------------------------------------------------------
 * Threading / blocking
 * ---------------------------------------------------------------------
 * rapidon_client_send() (and the get/post helpers) block the calling
 * thread until the request completes or times out; they may be called
 * concurrently on the same client from several threads. Do not call
 * the synchronous API from inside an async runtime's worker thread
 * that the library would have to block (e.g. a tokio task): use a
 * plain thread, or the async API below.
 *
 * rapidon_client_send_async() / rapidon_client_get_async() (ABI 1.1)
 * deep-copy the request, queue it on the library runtime and return
 * immediately. The completion callback fires exactly once on a
 * library worker thread (never the calling thread): on RAPIDON_OK it
 * receives a response it owns (destroy it); on failure the response
 * is NULL and error_message is borrowed for the callback's duration.
 * Validation errors return synchronously and the callback is not
 * invoked. The callback must not throw/longjmp and should be quick
 * (it occupies a runtime worker).
 *
 * Graceful shutdown: rapidon_client_inflight_count() reports sync +
 * async requests in flight; rapidon_client_shutdown(client, ms)
 * blocks until they drain or the timeout expires (0 = forever).
 * rapidon_client_destroy() also waits for in-flight async requests
 * (their callbacks run before destroy returns), so destroying a
 * client with pending async work is safe, just blocking.
 *
 * Logging: the library prints nothing by default. Rust embedders get
 * `tracing` events; C consumers register rapidon_set_log_callback()
 * (levels RAPIDON_LOG_ERROR..DEBUG). The callback may be invoked
 * from any thread, must not throw, and user_data must stay valid
 * while registered; pass NULL to unregister.
 *
 * ---------------------------------------------------------------------
 * Struct versioning
 * ---------------------------------------------------------------------
 * rapidon_client_options_t and rapidon_request_t start with struct_size.
 * Always initialise them with rapidon_client_options_init() /
 * rapidon_request_init() (or set struct_size = sizeof(...)). The library
 * only reads fields that fit inside struct_size, so binaries built
 * against an older, smaller struct keep working with a newer library.
 */
#ifndef RAPIDON_H
#define RAPIDON_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_WIN32) && defined(RAPIDON_SHARED)
#  ifdef RAPIDON_BUILDING
#    define RAPIDON_API __declspec(dllexport)
#  else
#    define RAPIDON_API __declspec(dllimport)
#  endif
#elif defined(__GNUC__) || defined(__clang__)
#  define RAPIDON_API __attribute__((visibility("default")))
#else
#  define RAPIDON_API
#endif

/* ------------------------------------------------------------------ */
/* Status codes                                                        */
/* ------------------------------------------------------------------ */
typedef enum rapidon_status {
    RAPIDON_OK = 0,
    RAPIDON_ERR_INVALID_ARGUMENT = 1, /* NULL/bad pointer, bad method, non-UTF-8 */
    RAPIDON_ERR_INVALID_URL = 2,
    RAPIDON_ERR_INVALID_HEADER = 3,
    RAPIDON_ERR_INVALID_PROXY = 4,    /* bad proxy URL/scheme at create time */
    RAPIDON_ERR_TIMEOUT = 5,
    RAPIDON_ERR_CONNECT = 6,          /* TCP/TLS/proxy connection failed */
    RAPIDON_ERR_REDIRECT = 7,         /* redirect policy violated */
    RAPIDON_ERR_BODY = 8,             /* reading the response body failed */
    RAPIDON_ERR_DECODE = 9,           /* decompression/decoding failed */
    RAPIDON_ERR_JSON = 10,
    RAPIDON_ERR_REQUEST = 11,         /* other transport/request failure */
    RAPIDON_ERR_CAPTURE_DISABLED = 12,/* capture call on a client without capture */
    RAPIDON_ERR_INTERNAL = 13,        /* unexpected internal failure (incl. panic) */
    RAPIDON_ERR_CANCELLED = 14,       /* request cancelled (ABI 1.1) */
    RAPIDON_ERR_DNS = 15,             /* DNS resolution failed (ABI 1.1) */
    RAPIDON_ERR_PROXY = 16,           /* proxy failure at request time (ABI 1.1) */
    RAPIDON_ERR_TLS = 17,             /* TLS handshake/verification failed (ABI 1.1) */
    RAPIDON_ERR_UNSUPPORTED = 18,     /* unsupported scheme/feature (ABI 1.1) */
    RAPIDON_ERR_WEBSOCKET = 19        /* WebSocket failure (ABI 1.1) */
} rapidon_status_t;

/* Opaque handles. */
typedef struct rapidon_client rapidon_client_t;
typedef struct rapidon_response rapidon_response_t;

/* ------------------------------------------------------------------ */
/* Version / errors                                                    */
/* ------------------------------------------------------------------ */

/* Library version string, e.g. "0.1.0". Static storage, never freed. */
RAPIDON_API const char *rapidon_version(void);

/* ABI version as (major << 16) | minor. This header is 1.1. */
RAPIDON_API uint32_t rapidon_abi_version(void);

/* Static name for a status code, e.g. "RAPIDON_ERR_TIMEOUT".
 * Unknown codes yield "RAPIDON_ERR_UNKNOWN". Never NULL, never freed. */
RAPIDON_API const char *rapidon_status_string(rapidon_status_t status);

/* Last error message on this thread ("" if none). Borrowed; see header
 * ownership rules. Never NULL. */
RAPIDON_API const char *rapidon_last_error(void);

/* Status code of the last error on this thread (RAPIDON_OK if none). */
RAPIDON_API rapidon_status_t rapidon_last_error_code(void);

/* Free a string owned by the caller (currently: export_har output).
 * NULL is accepted; freeing the same string twice, or passing a
 * borrowed/static/foreign pointer, is a no-op (the library only
 * frees strings it issued). */
RAPIDON_API void rapidon_string_free(char *s);

/* Log levels for rapidon_set_log_callback(). */
enum {
    RAPIDON_LOG_ERROR = 1,
    RAPIDON_LOG_WARN = 2,
    RAPIDON_LOG_INFO = 3,
    RAPIDON_LOG_DEBUG = 4
};

/* Optional process-wide log sink (NULL callback unregisters).
 * message is borrowed for the call's duration. See threading notes. */
typedef void (*rapidon_log_callback_t)(void *user_data, int32_t level,
                                       const char *message);
RAPIDON_API void rapidon_set_log_callback(rapidon_log_callback_t callback,
                                          void *user_data);

/* ------------------------------------------------------------------ */
/* Client                                                              */
/* ------------------------------------------------------------------ */

typedef struct rapidon_client_options {
    uint32_t struct_size;        /* set by rapidon_client_options_init() */
    const char *proxy_url;       /* NULL = direct. "http://[user:pass@]host:port",
                                    "https://...", "socks5://...", "socks5h://..."
                                    (remote DNS). Unreachable proxy = error,
                                    never a silent direct fallback. */
    const char *user_agent;      /* NULL = library default "RAPIDON/<version>" */
    uint64_t timeout_ms;         /* total request timeout; 0 = no timeout.
                                    Default 30000. */
    uint64_t connect_timeout_ms; /* TCP/TLS connect timeout; 0 = none.
                                    Default 10000. */
    int32_t redirect_limit;      /* -1 = follow up to 10 (default),
                                    0 = never follow, n = follow at most n */
    uint8_t enable_cookies;      /* default 1 */
    uint8_t enable_capture;      /* default 0; enables HAR capture */
    uint8_t compression;         /* gzip/brotli/deflate; default 1 */
    uint8_t reserved;            /* must be 0 */
    size_t capture_max_entries;  /* default 10000 (capture only) */
    size_t capture_max_body_bytes; /* per-body capture limit, default 1 MiB;
                                      0 = store bodies in full */
} rapidon_client_options_t;

/* Fill *options with the documented defaults. NULL is a no-op. */
RAPIDON_API void rapidon_client_options_init(rapidon_client_options_t *options);

/* Create a client. options may be NULL (= all defaults).
 * On success *out_client owns the handle; on failure it is NULL. */
RAPIDON_API rapidon_status_t rapidon_client_create(
    const rapidon_client_options_t *options,
    rapidon_client_t **out_client);

/* Destroy a client. NULL is a no-op, as is destroying the same
 * client twice. Waits gracefully for in-flight async requests
 * (callbacks run first). Calls already in flight on other threads
 * complete safely; calls started after destroy fail with
 * RAPIDON_ERR_INVALID_ARGUMENT. */
RAPIDON_API void rapidon_client_destroy(rapidon_client_t *client);

/* Requests currently in flight (sync on other threads + async). */
RAPIDON_API rapidon_status_t rapidon_client_inflight_count(
    rapidon_client_t *client, size_t *out_count);

/* Block until in-flight requests drain or timeout_ms expires
 * (0 = wait forever). RAPIDON_OK when drained, RAPIDON_ERR_TIMEOUT
 * otherwise. Does not destroy the client or reject new requests. */
RAPIDON_API rapidon_status_t rapidon_client_shutdown(
    rapidon_client_t *client, uint64_t timeout_ms);

/* Insert a cookie, e.g. url="https://example.com/",
 * cookie="session=abc; Path=/". Requires enable_cookies. */
RAPIDON_API rapidon_status_t rapidon_client_set_cookie(
    rapidon_client_t *client, const char *url, const char *cookie);

/* ------------------------------------------------------------------ */
/* Requests                                                            */
/* ------------------------------------------------------------------ */

typedef struct rapidon_header {
    const char *name;
    const char *value;
} rapidon_header_t;

typedef struct rapidon_request {
    uint32_t struct_size;          /* set by rapidon_request_init() */
    const char *method;            /* "GET", "POST", "PUT", ... (required) */
    const char *url;               /* absolute URL (required) */
    const rapidon_header_t *headers; /* borrowed array, may be NULL */
    size_t header_count;           /* at most 8192; larger is
                                      RAPIDON_ERR_INVALID_ARGUMENT */
    const uint8_t *body;           /* borrowed bytes; NULL + body_len 0 = no body.
                                      Non-NULL + body_len 0 = empty body. */
    size_t body_len;               /* at most 1 GiB; larger is
                                      RAPIDON_ERR_INVALID_ARGUMENT */
    const char *content_type;      /* NULL = none; sets Content-Type,
                                      overriding a same-named header entry */
    uint64_t timeout_ms;           /* per-request total timeout;
                                      0 = use the client timeout */
} rapidon_request_t;

/* Fill *request with defaults (method "GET", everything else empty).
 * NULL is a no-op. */
RAPIDON_API void rapidon_request_init(rapidon_request_t *request);

/* Send a request, blocking until the full response body is received.
 * On success *out_response owns the response; on failure it is NULL. */
RAPIDON_API rapidon_status_t rapidon_client_send(
    rapidon_client_t *client,
    const rapidon_request_t *request,
    rapidon_response_t **out_response);

/* Convenience GET. Same ownership/error rules as rapidon_client_send. */
RAPIDON_API rapidon_status_t rapidon_client_get(
    rapidon_client_t *client, const char *url,
    rapidon_response_t **out_response);

/* Convenience POST with a raw body. content_type may be NULL.
 * body may be NULL only when body_len is 0. */
RAPIDON_API rapidon_status_t rapidon_client_post(
    rapidon_client_t *client, const char *url,
    const uint8_t *body, size_t body_len, const char *content_type,
    rapidon_response_t **out_response);

/* ------------------------------------------------------------------ */
/* Async requests (ABI 1.1, callback completion)                       */
/* ------------------------------------------------------------------ */

/* Completion callback: exactly once, on a library worker thread.
 * RAPIDON_OK: response owned by the recipient (destroy it).
 * Failure: response NULL, error_message borrowed during callback. */
typedef void (*rapidon_response_callback_t)(void *user_data,
                                            rapidon_status_t status,
                                            rapidon_response_t *response,
                                            const char *error_message);

/* Queue a request, deep-copying it before returning. Validation
 * errors return synchronously (callback not invoked); transport
 * results always arrive via the callback. */
RAPIDON_API rapidon_status_t rapidon_client_send_async(
    rapidon_client_t *client, const rapidon_request_t *request,
    rapidon_response_callback_t callback, void *user_data);

/* Convenience async GET; same contract as rapidon_client_send_async. */
RAPIDON_API rapidon_status_t rapidon_client_get_async(
    rapidon_client_t *client, const char *url,
    rapidon_response_callback_t callback, void *user_data);

/* ------------------------------------------------------------------ */
/* Response (all returned pointers are borrowed from the response)     */
/* ------------------------------------------------------------------ */

/* HTTP status code, e.g. 200. 0 if response is NULL. */
RAPIDON_API uint16_t rapidon_response_status(const rapidon_response_t *response);

/* Final URL after redirects. "" if response is NULL. */
RAPIDON_API const char *rapidon_response_url(const rapidon_response_t *response);

/* "HTTP/1.1", "HTTP/2.0", ... "" if response is NULL. */
RAPIDON_API const char *rapidon_response_http_version(
    const rapidon_response_t *response);

RAPIDON_API size_t rapidon_response_header_count(
    const rapidon_response_t *response);

/* Header by index (0 <= index < count). The out_name and out_value
 * pointers are borrowed. RAPIDON_ERR_INVALID_ARGUMENT if out of
 * range or response is NULL. */
RAPIDON_API rapidon_status_t rapidon_response_header_at(
    const rapidon_response_t *response, size_t index,
    const char **out_name, const char **out_value);

/* First header value with this name (case-insensitive), or NULL.
 * Borrowed from the response. */
RAPIDON_API const char *rapidon_response_header_get(
    const rapidon_response_t *response, const char *name);

/* Response body bytes (may contain NULs; not NUL-terminated data —
 * use *out_len). Either out parameter may be NULL if unwanted.
 * For an empty body *out_data may still be non-NULL with *out_len 0. */
RAPIDON_API rapidon_status_t rapidon_response_body(
    const rapidon_response_t *response,
    const uint8_t **out_data, size_t *out_len);

/* Destroy a response. NULL is a no-op, as is destroying the
 * same response twice. */
RAPIDON_API void rapidon_response_destroy(rapidon_response_t *response);

/* ------------------------------------------------------------------ */
/* Capture / HAR (client must have been created with enable_capture)   */
/* ------------------------------------------------------------------ */

/* Number of captured exchanges. RAPIDON_ERR_CAPTURE_DISABLED if the
 * client was created without capture. */
RAPIDON_API rapidon_status_t rapidon_client_capture_count(
    rapidon_client_t *client, size_t *out_count);

/* Drop all captured exchanges. */
RAPIDON_API rapidon_status_t rapidon_client_capture_clear(
    rapidon_client_t *client);

/* Export captured exchanges as a HAR 1.2 JSON document.
 * *out_har is owned by the caller: release with rapidon_string_free().
 * out_len (may be NULL) receives the byte length excluding the NUL. */
RAPIDON_API rapidon_status_t rapidon_client_export_har(
    rapidon_client_t *client, char **out_har, size_t *out_len);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* RAPIDON_H */
