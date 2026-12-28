// rapidon.hpp — C++20 RAII wrapper over the librapidon C ABI (rapidon.h).
//
// Header-only: link against librapidon (shared or static) and include
// this file. The C ABI contract (ownership, threading, errors) is in
// rapidon.h; this wrapper turns it into value types + exceptions:
//
//   rapidon::Client client;                       // defaults
//   auto resp = client.get("http://127.0.0.1:8931/health");
//   if (resp.ok()) std::cout << resp.text();
//
//   rapidon::ClientOptions opts;
//   opts.proxy_url = "socks5h://127.0.0.1:1080";  // unreachable = throw
//   opts.enable_capture = true;
//   rapidon::Client capturing{opts};
//   capturing.post(url, R"({"a":1})", "application/json");
//   std::string har = capturing.export_har();     // HAR 1.2 JSON
//
// Errors throw rapidon::Error carrying the C status code. An HTTP error
// status (404/500/...) does not throw; read Response::status().
// Client::send/get/post are thread-safe on a shared client (see the C
// header); Response accessors are read-only. Synchronous calls block
// the calling thread — do not call them from an async runtime worker
// you must not block. send_async/get_async/post_async return a
// std::future<Response> completed on a library worker thread:
//
//   auto fut = client.get_async(url);
//   auto resp = fut.get();            // throws rapidon::Error on failure
//
// Client::shutdown(timeout) waits gracefully for in-flight work;
// destroying a Client also waits for pending async requests.
#pragma once

#include <chrono>
#include <future>
#include <memory>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <stdexcept>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include "rapidon.h"

namespace rapidon {

/// Error thrown by every wrapper call that fails in librapidon.
class Error : public std::runtime_error {
public:
    Error(rapidon_status_t code, const std::string& message)
        : std::runtime_error(message), code_(code) {}

    [[nodiscard]] rapidon_status_t code() const noexcept { return code_; }

private:
    rapidon_status_t code_;
};

namespace detail {
inline void check(rapidon_status_t status) {
    if (status != RAPIDON_OK) {
        const char* msg = rapidon_last_error();
        throw Error(status, (msg != nullptr && msg[0] != '\0')
                                ? msg
                                : rapidon_status_string(status));
    }
}
} // namespace detail

/// Library version, e.g. "0.1.0".
inline std::string version() { return rapidon_version(); }

/// ABI version as (major << 16) | minor.
inline std::uint32_t abi_version() { return rapidon_abi_version(); }

/// Last librapidon error message on this thread ("" if none).
inline std::string last_error() { return rapidon_last_error(); }

struct ClientOptions {
    /// e.g. "http://user:pass@127.0.0.1:8080", "socks5h://127.0.0.1:1080".
    /// Unreachable proxy throws; there is no silent direct fallback.
    std::optional<std::string> proxy_url;
    std::optional<std::string> user_agent;
    /// Total request timeout; std::nullopt = no timeout.
    std::optional<std::chrono::milliseconds> timeout{std::chrono::seconds(30)};
    /// TCP/TLS connect timeout; std::nullopt = none.
    std::optional<std::chrono::milliseconds> connect_timeout{std::chrono::seconds(10)};
    /// -1 = follow up to 10, 0 = never follow, n = follow at most n.
    int redirect_limit = -1;
    bool enable_cookies = true;
    bool enable_capture = false;
    bool compression = true; // gzip/brotli/deflate
    std::size_t capture_max_entries = 10'000;
    /// Per-body capture limit; 0 = store bodies in full.
    std::size_t capture_max_body_bytes = 1024 * 1024;
};

struct Request {
    std::string method = "GET";
    std::string url;
    std::vector<std::pair<std::string, std::string>> headers;
    /// std::nullopt = no body; "" = empty body.
    std::optional<std::string> body;
    std::optional<std::string> content_type;
    /// Per-request total timeout; std::nullopt = client timeout.
    std::optional<std::chrono::milliseconds> timeout;
};

/// Owning, move-only HTTP response. Borrowed views (body(), url(), ...)
/// stay valid until this object is destroyed or moved-from.
class Response {
public:
    Response() = default;
    explicit Response(rapidon_response_t* handle) noexcept : handle_(handle) {}
    ~Response() { rapidon_response_destroy(handle_); }

    Response(const Response&) = delete;
    Response& operator=(const Response&) = delete;
    Response(Response&& other) noexcept : handle_(std::exchange(other.handle_, nullptr)) {}
    Response& operator=(Response&& other) noexcept {
        if (this != &other) {
            rapidon_response_destroy(handle_);
            handle_ = std::exchange(other.handle_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] bool valid() const noexcept { return handle_ != nullptr; }
    [[nodiscard]] std::uint16_t status() const noexcept {
        return rapidon_response_status(handle_);
    }
    [[nodiscard]] bool ok() const noexcept {
        const auto s = status();
        return s >= 200 && s < 300;
    }
    [[nodiscard]] std::string_view url() const noexcept {
        return rapidon_response_url(handle_);
    }
    [[nodiscard]] std::string_view http_version() const noexcept {
        return rapidon_response_http_version(handle_);
    }
    /// Raw body bytes as a view (may contain NULs).
    [[nodiscard]] std::string_view body() const {
        const std::uint8_t* data = nullptr;
        std::size_t len = 0;
        detail::check(rapidon_response_body(handle_, &data, &len));
        return {reinterpret_cast<const char*>(data), len};
    }
    [[nodiscard]] std::string text() const { return std::string(body()); }
    [[nodiscard]] std::vector<std::pair<std::string, std::string>> headers() const {
        std::vector<std::pair<std::string, std::string>> out;
        const std::size_t n = rapidon_response_header_count(handle_);
        out.reserve(n);
        for (std::size_t i = 0; i < n; ++i) {
            const char* name = nullptr;
            const char* value = nullptr;
            detail::check(rapidon_response_header_at(handle_, i, &name, &value));
            out.emplace_back(name, value);
        }
        return out;
    }
    /// First header value with this name (case-insensitive), if present.
    [[nodiscard]] std::optional<std::string> header(std::string_view name) const {
        const std::string key(name);
        const char* value = rapidon_response_header_get(handle_, key.c_str());
        if (value == nullptr) return std::nullopt;
        return std::string(value);
    }
    [[nodiscard]] rapidon_response_t* native_handle() const noexcept { return handle_; }

private:
    rapidon_response_t* handle_ = nullptr;
};

/// Owning, move-only HTTP client. send()/get()/post() may be called
/// concurrently on the same client from several threads.
class Client {
public:
    Client() : Client(ClientOptions{}) {}

    explicit Client(const ClientOptions& options) {
        rapidon_client_options_t c{};
        rapidon_client_options_init(&c);
        c.proxy_url = options.proxy_url ? options.proxy_url->c_str() : nullptr;
        c.user_agent = options.user_agent ? options.user_agent->c_str() : nullptr;
        c.timeout_ms = options.timeout
                           ? static_cast<std::uint64_t>(options.timeout->count())
                           : 0;
        c.connect_timeout_ms = options.connect_timeout
                                   ? static_cast<std::uint64_t>(options.connect_timeout->count())
                                   : 0;
        c.redirect_limit = options.redirect_limit;
        c.enable_cookies = options.enable_cookies ? 1 : 0;
        c.enable_capture = options.enable_capture ? 1 : 0;
        c.compression = options.compression ? 1 : 0;
        c.capture_max_entries = options.capture_max_entries;
        c.capture_max_body_bytes = options.capture_max_body_bytes;
        detail::check(rapidon_client_create(&c, &handle_));
    }

    ~Client() { rapidon_client_destroy(handle_); }

    Client(const Client&) = delete;
    Client& operator=(const Client&) = delete;
    Client(Client&& other) noexcept : handle_(std::exchange(other.handle_, nullptr)) {}
    Client& operator=(Client&& other) noexcept {
        if (this != &other) {
            rapidon_client_destroy(handle_);
            handle_ = std::exchange(other.handle_, nullptr);
        }
        return *this;
    }

    Response send(const Request& request) {
        std::vector<rapidon_header_t> headers;
        headers.reserve(request.headers.size());
        for (const auto& [name, value] : request.headers) {
            headers.push_back({name.c_str(), value.c_str()});
        }
        rapidon_request_t c{};
        rapidon_request_init(&c);
        c.method = request.method.c_str();
        c.url = request.url.c_str();
        c.headers = headers.empty() ? nullptr : headers.data();
        c.header_count = headers.size();
        if (request.body) {
            c.body = reinterpret_cast<const std::uint8_t*>(request.body->data());
            c.body_len = request.body->size();
        }
        c.content_type = request.content_type ? request.content_type->c_str() : nullptr;
        c.timeout_ms = request.timeout
                           ? static_cast<std::uint64_t>(request.timeout->count())
                           : 0;
        rapidon_response_t* out = nullptr;
        detail::check(rapidon_client_send(handle_, &c, &out));
        return Response(out);
    }

    Response get(std::string_view url,
                 std::vector<std::pair<std::string, std::string>> headers = {}) {
        Request request;
        request.method = "GET";
        request.url = std::string(url);
        request.headers = std::move(headers);
        return send(request);
    }

    Response post(std::string_view url, std::string_view body,
                  std::optional<std::string> content_type = std::nullopt,
                  std::vector<std::pair<std::string, std::string>> headers = {}) {
        Request request;
        request.method = "POST";
        request.url = std::string(url);
        request.headers = std::move(headers);
        request.body = std::string(body);
        request.content_type = std::move(content_type);
        return send(request);
    }

    /// Queue a request without blocking; the future completes on a
    /// library worker thread with the Response, or throws
    /// rapidon::Error (via future::get) on transport failure.
    /// Validation errors throw synchronously from this call.
    std::future<Response> send_async(const Request& request) {
        auto promise = std::make_shared<std::promise<Response>>();
        std::future<Response> future = promise->get_future();
        // Keep the promise alive until the callback fires; the raw
        // pointer handed to C is released by the callback itself.
        auto* holder = new std::shared_ptr<std::promise<Response>>(promise);
        std::vector<rapidon_header_t> headers;
        headers.reserve(request.headers.size());
        for (const auto& [name, value] : request.headers) {
            headers.push_back({name.c_str(), value.c_str()});
        }
        rapidon_request_t c{};
        rapidon_request_init(&c);
        c.method = request.method.c_str();
        c.url = request.url.c_str();
        c.headers = headers.empty() ? nullptr : headers.data();
        c.header_count = headers.size();
        if (request.body) {
            c.body = reinterpret_cast<const std::uint8_t*>(request.body->data());
            c.body_len = request.body->size();
        }
        c.content_type = request.content_type ? request.content_type->c_str() : nullptr;
        c.timeout_ms = request.timeout
                           ? static_cast<std::uint64_t>(request.timeout->count())
                           : 0;
        const rapidon_status_t status = rapidon_client_send_async(
            handle_, &c,
            // noexcept + catch-all: a C++ exception must never unwind
            // across the C ABI into the Rust library (foreign unwind
            // through Rust frames is UB/abort, not a catchable error).
            [](void* user_data, rapidon_status_t st,
               rapidon_response_t* response,
               const char* error_message) noexcept {
                auto* held =
                    static_cast<std::shared_ptr<std::promise<Response>>*>(user_data);
                std::shared_ptr<std::promise<Response>> promise = *held;
                delete held;
                try {
                    if (st == RAPIDON_OK) {
                        promise->set_value(Response(response));
                    } else {
                        promise->set_exception(std::make_exception_ptr(Error(
                            st, (error_message != nullptr && error_message[0] != '\0')
                                    ? error_message
                                    : rapidon_status_string(st))));
                    }
                } catch (...) {
                    // Promise already satisfied or allocation failed:
                    // still release the response we own, then swallow.
                    rapidon_response_destroy(response);
                }
            },
            holder);
        if (status != RAPIDON_OK) {
            delete holder; // callback was not queued
            detail::check(status);
        }
        return future;
    }

    std::future<Response> get_async(
        std::string_view url,
        std::vector<std::pair<std::string, std::string>> headers = {}) {
        Request request;
        request.method = "GET";
        request.url = std::string(url);
        request.headers = std::move(headers);
        return send_async(request);
    }

    std::future<Response> post_async(
        std::string_view url, std::string_view body,
        std::optional<std::string> content_type = std::nullopt,
        std::vector<std::pair<std::string, std::string>> headers = {}) {
        Request request;
        request.method = "POST";
        request.url = std::string(url);
        request.headers = std::move(headers);
        request.body = std::string(body);
        request.content_type = std::move(content_type);
        return send_async(request);
    }

    /// Requests currently in flight (sync on other threads + async).
    [[nodiscard]] std::size_t inflight_count() {
        std::size_t count = 0;
        detail::check(rapidon_client_inflight_count(handle_, &count));
        return count;
    }

    /// Graceful shutdown: wait until in-flight requests drain.
    /// Returns false if the timeout expired first (std::nullopt =
    /// wait forever). Does not destroy the client.
    bool shutdown(std::optional<std::chrono::milliseconds> timeout = std::nullopt) {
        const rapidon_status_t status = rapidon_client_shutdown(
            handle_,
            timeout ? static_cast<std::uint64_t>(timeout->count()) : 0);
        if (status == RAPIDON_ERR_TIMEOUT) return false;
        detail::check(status);
        return true;
    }

    /// Insert a cookie, e.g. set_cookie("https://example.com/", "a=b; Path=/").
    void set_cookie(std::string_view url, std::string_view cookie) {
        const std::string u(url), c(cookie);
        detail::check(rapidon_client_set_cookie(handle_, u.c_str(), c.c_str()));
    }

    // Capture (client must have been created with enable_capture=true;
    // otherwise these throw Error with RAPIDON_ERR_CAPTURE_DISABLED).
    [[nodiscard]] std::size_t capture_count() {
        std::size_t count = 0;
        detail::check(rapidon_client_capture_count(handle_, &count));
        return count;
    }
    void capture_clear() { detail::check(rapidon_client_capture_clear(handle_)); }
    /// Captured exchanges as a HAR 1.2 JSON document.
    [[nodiscard]] std::string export_har() {
        char* har = nullptr;
        std::size_t len = 0;
        detail::check(rapidon_client_export_har(handle_, &har, &len));
        // unique_ptr guard: no leak if the string copy throws.
        const std::unique_ptr<char, decltype(&rapidon_string_free)> guard(
            har, &rapidon_string_free);
        return std::string(har, len);
    }

    [[nodiscard]] rapidon_client_t* native_handle() const noexcept { return handle_; }

private:
    rapidon_client_t* handle_ = nullptr;
};

} // namespace rapidon
