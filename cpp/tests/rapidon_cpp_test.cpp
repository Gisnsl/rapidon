// rapidon_cpp_test — standalone C++20 test of librapidon + the RAII
// wrapper. No Python involved in the test itself; it talks HTTP to the
// RAPIDON local test server (tests/testserver/server.py), whose base
// URL is argv[1] (default http://127.0.0.1:8931). Use run_tests.sh to
// start the server, run this + the C smoke test, and stop the server.
//
// Exit code 0 = every check passed. Each check prints one line.
#include <chrono>
#include <cstring>
#include <iostream>
#include <string>

#include "rapidon/rapidon.hpp"

namespace {

int failures = 0;
int checks = 0;

void check(bool ok, const std::string& what) {
    ++checks;
    std::cout << (ok ? "PASS " : "FAIL ") << what << '\n';
    if (!ok) ++failures;
}

bool contains(std::string_view haystack, std::string_view needle) {
    return haystack.find(needle) != std::string_view::npos;
}

} // namespace

int main(int argc, char** argv) {
    const std::string base = argc > 1 ? argv[1] : "http://127.0.0.1:8931";
    std::cout << "librapidon " << rapidon::version() << " (ABI "
              << (rapidon::abi_version() >> 16) << '.'
              << (rapidon::abi_version() & 0xffff) << ") against " << base << '\n';
    check(!rapidon::version().empty(), "version() non-empty");
    check(rapidon::abi_version() == ((1u << 16) | 1u), "abi_version() == 1.1");

    try {
        rapidon::Client client;

        // --- GET + status/headers/body ---------------------------------
        {
            auto resp = client.get(base + "/health");
            check(resp.status() == 200, "GET /health -> 200");
            check(resp.ok(), "GET /health ok()");
            check(contains(resp.text(), "rapidon-testserver"),
                  "GET /health body names the test server");
            auto ct = resp.header("content-type");
            check(ct && contains(*ct, "application/json"),
                  "GET /health content-type is JSON (case-insensitive lookup)");
            check(!resp.headers().empty(), "GET /health exposes headers");
            check(contains(resp.url(), "/health"), "response url() is the final URL");
            check(contains(resp.http_version(), "HTTP/"),
                  "response http_version() reported: " +
                      std::string(resp.http_version()));
        }

        // --- Custom request headers are really sent ---------------------
        {
            auto resp = client.get(base + "/headers",
                                   {{"X-Rapidon-Test", "phase6-ffi"}});
            check(resp.status() == 200, "GET /headers -> 200");
            check(contains(resp.text(), "phase6-ffi"),
                  "custom header X-Rapidon-Test echoed by server");
        }

        // --- POST JSON ---------------------------------------------------
        {
            auto resp = client.post(base + "/api/echo",
                                    R"({"hello":"rapidon","n":42})",
                                    "application/json");
            check(resp.status() == 200, "POST /api/echo -> 200");
            const std::string body = resp.text();
            check(contains(body, "\"method\": \"POST\"") ||
                      contains(body, "\"method\":\"POST\""),
                  "POST echo reports method POST");
            check(contains(body, "rapidon") && contains(body, "42"),
                  "POST JSON payload echoed");
            check(contains(body, "application/json"),
                  "POST content-type reached the server");
        }

        // --- HTTP error status is not an exception -----------------------
        {
            auto resp = client.get(base + "/status/404");
            check(resp.status() == 404, "GET /status/404 -> 404, no throw");
            check(!resp.ok(), "404 is not ok()");
        }

        // --- Cookies ------------------------------------------------------
        {
            auto set = client.get(base + "/set-cookie?name=ffi_cookie&value=ffi_value");
            check(set.status() == 200, "GET /set-cookie -> 200");
            auto echo = client.get(base + "/cookies");
            check(contains(echo.text(), "ffi_value"),
                  "cookie jar replays the cookie on the next request");
        }

        // --- Invalid URL -> typed error -----------------------------------
        {
            bool threw = false;
            rapidon_status_t code = RAPIDON_OK;
            try {
                (void)client.get("not a url");
            } catch (const rapidon::Error& e) {
                threw = true;
                code = e.code();
                std::cout << "     invalid-url error: "
                          << rapidon_status_string(code) << ": " << e.what() << '\n';
            }
            check(threw && code == RAPIDON_ERR_INVALID_URL,
                  "invalid URL throws Error(RAPIDON_ERR_INVALID_URL)");
        }

        // --- Per-request timeout -------------------------------------------
        {
            rapidon::Request req;
            req.url = base + "/slow?seconds=2";
            req.timeout = std::chrono::milliseconds(200);
            bool threw = false;
            rapidon_status_t code = RAPIDON_OK;
            try {
                (void)client.send(req);
            } catch (const rapidon::Error& e) {
                threw = true;
                code = e.code();
                std::cout << "     timeout error: " << rapidon_status_string(code)
                          << ": " << e.what() << '\n';
            }
            check(threw && code == RAPIDON_ERR_TIMEOUT,
                  "200ms timeout on /slow?seconds=2 throws Error(RAPIDON_ERR_TIMEOUT)");
        }

        // --- Capture + HAR export -------------------------------------------
        {
            rapidon::ClientOptions opts;
            opts.enable_capture = true;
            rapidon::Client capturing(opts);
            check(capturing.capture_count() == 0, "capture starts empty");
            (void)capturing.get(base + "/health");
            (void)capturing.post(base + "/api/echo", R"({"cap":true})",
                                 "application/json");
            check(capturing.capture_count() == 2, "capture recorded 2 exchanges");
            const std::string har = capturing.export_har();
            check(contains(har, "\"log\"") && contains(har, "\"version\": \"1.2\""),
                  "HAR export is a HAR 1.2 document");
            check(contains(har, "/health") && contains(har, "/api/echo"),
                  "HAR contains both captured URLs");
            check(contains(har, "\"POST\""), "HAR contains the POST entry");
            capturing.capture_clear();
            check(capturing.capture_count() == 0, "capture_clear empties the store");
        }

        // --- Capture calls without capture -> typed error -------------------
        {
            bool threw = false;
            rapidon_status_t code = RAPIDON_OK;
            try {
                (void)client.capture_count();
            } catch (const rapidon::Error& e) {
                threw = true;
                code = e.code();
            }
            check(threw && code == RAPIDON_ERR_CAPTURE_DISABLED,
                  "capture_count without capture throws RAPIDON_ERR_CAPTURE_DISABLED");
        }

        // --- Async API (ABI 1.1): future completion -------------------------
        {
            auto future = client.get_async(base + "/health");
            auto resp = future.get();
            check(resp.status() == 200, "get_async /health -> 200 via future");
            check(contains(resp.text(), "rapidon-testserver"),
                  "get_async body delivered");
            check(client.inflight_count() == 0,
                  "inflight_count() back to 0 after async completion");
            check(client.shutdown(std::chrono::seconds(5)),
                  "shutdown() drains and returns true");
            // Async failure arrives through the future, not a throw here.
            rapidon::ClientOptions bad_opts;
            bad_opts.proxy_url = "http://127.0.0.1:1";
            bad_opts.timeout = std::chrono::seconds(5);
            bad_opts.connect_timeout = std::chrono::seconds(3);
            rapidon::Client bad(bad_opts);
            bool threw = false;
            try {
                auto f = bad.get_async(base + "/health");
                (void)f.get();
            } catch (const rapidon::Error& e) {
                threw = e.code() == RAPIDON_ERR_CONNECT ||
                        e.code() == RAPIDON_ERR_REQUEST;
            }
            check(threw, "async proxy failure throws rapidon::Error from future::get");
            check(bad.shutdown(std::chrono::seconds(5)),
                  "shutdown() after async failure drains");
        }

        // --- Unreachable proxy: error, never silent direct fallback --------
        {
            rapidon::ClientOptions opts;
            opts.proxy_url = "http://127.0.0.1:1"; // nothing listens on port 1
            opts.timeout = std::chrono::seconds(5);
            opts.connect_timeout = std::chrono::seconds(3);
            rapidon::Client proxied(opts);
            bool threw = false;
            rapidon_status_t code = RAPIDON_OK;
            std::string message;
            try {
                // The server IS reachable directly; success here would
                // prove a forbidden silent fallback.
                auto resp = proxied.get(base + "/health");
                std::cout << "     proxy request unexpectedly succeeded with "
                          << resp.status() << '\n';
            } catch (const rapidon::Error& e) {
                threw = true;
                code = e.code();
                message = e.what();
            }
            std::cout << "     proxy error: " << rapidon_status_string(code) << ": "
                      << message << '\n';
            check(threw, "unreachable proxy throws instead of falling back to direct");
            check(code == RAPIDON_ERR_CONNECT || code == RAPIDON_ERR_REQUEST,
                  "proxy failure is a connect/request error code");
            check(!message.empty(), "proxy failure carries a message");
        }

        // --- Invalid proxy rejected at create time --------------------------
        {
            rapidon::ClientOptions opts;
            opts.proxy_url = "ftp://127.0.0.1:21";
            bool threw = false;
            rapidon_status_t code = RAPIDON_OK;
            try {
                rapidon::Client bad(opts);
            } catch (const rapidon::Error& e) {
                threw = true;
                code = e.code();
            }
            check(threw && code == RAPIDON_ERR_INVALID_PROXY,
                  "ftp:// proxy throws RAPIDON_ERR_INVALID_PROXY at create");
        }
    } catch (const std::exception& e) {
        std::cout << "FAIL unexpected exception: " << e.what() << '\n';
        ++failures;
    }

    std::cout << (failures == 0 ? "ALL PASS" : "FAILURES") << ": "
              << (checks - failures) << '/' << checks << " checks passed\n";
    return failures == 0 ? 0 : 1;
}
