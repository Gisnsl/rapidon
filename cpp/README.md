# RAPIDON C / C++ — librapidon + rapidon.hpp

A stable C ABI (`librapidon`, shared + static) and a header-only C++20
RAII wrapper over it. Scope: HTTP client (synchronous + callback-async, ABI 1.1) (any method,
custom headers, proxy, timeouts, cookies, redirects,
gzip/brotli/deflate, HTTP/2 over TLS) plus optional traffic capture
with HAR 1.2 export — built on `rapidon-network` + `rapidon-capture`.

**The Obscura/V8 browser engine is deliberately not linked.** The
engine driver binary is ~58 MiB (no-render build); this library is a
few MiB (measured sizes below). HTTP/HAR consumers never pay for V8.
If a browser C ABI is wanted later it belongs in a separate library
(e.g. `librapidon-browser`) or behind a Cargo feature, so this
library's size and ABI stay stable.

## Layout

| Path | What |
|---|---|
| `../crates/rapidon-ffi/` | Rust crate producing `librapidon.so` / `librapidon.a` (cdylib + staticlib) |
| `../crates/rapidon-ffi/include/rapidon.h` | The C ABI contract: ownership, errors, threading, struct versioning |
| `include/rapidon/rapidon.hpp` | C++20 RAII wrapper (`rapidon::Client`, `rapidon::Response`, `rapidon::Error`) |
| `examples/http_get.cpp` | Minimal example |
| `tests/rapidon_cpp_test.cpp` | Standalone C++ test (no Python in the test) |
| `tests/c_smoke.c` | Pure-C smoke test of the ABI |
| `tests/test_server.cpp` | Tiny standalone HTTP test server (same endpoint shapes as `../tests/testserver/server.py`) so the tests need no Python |
| `tests/run_tests.sh` | Starts the C++ test server (falls back to `server.py`), runs both tests, stops it |

`crates/rapidon-ffi` carries an empty `[workspace]` table so it builds
standalone without touching the RAPIDON root workspace. To merge it
into the root workspace: add `"crates/rapidon-ffi"` to the root
`members`, delete the empty `[workspace]` table from its `Cargo.toml`,
and (optionally) move its `[profile.release]` size settings into the
root profile — nothing else changes.

## Build

Prerequisites: Rust (cargo), CMake ≥ 3.16, a C++20 compiler.

One command does everything (CMake runs `cargo build --release` for
librapidon itself):

```sh
cmake -S cpp -B cpp/build
cmake --build cpp/build
```

Or build the Rust library by hand and point CMake at it:

```sh
cargo build --release --manifest-path crates/rapidon-ffi/Cargo.toml
cmake -S cpp -B cpp/build -DRAPIDON_BUILD_RUST=OFF
cmake --build cpp/build
```

CMake options:

| Option | Default | Meaning |
|---|---|---|
| `RAPIDON_BUILD_RUST` | `ON` | Build librapidon with cargo during the CMake build |
| `RAPIDON_LINK_STATIC` | `OFF` | Link `librapidon.a` instead of the shared library |
| `RAPIDON_BUILD_EXAMPLES` | `ON` | Build `rapidon_http_get` |
| `RAPIDON_BUILD_TESTS` | `ON` | Build `rapidon_cpp_test` + `rapidon_c_smoke`, register ctest |
| `RAPIDON_FFI_TARGET_DIR` | `crates/rapidon-ffi/target/release` | Where librapidon lives |

Targets for `add_subdirectory(cpp)` consumers: `rapidon::cpp`
(header-only wrapper, links the C library) and `rapidon::rapidon`
(the C library alone).

Without CMake, plain g++ works too:

```sh
cargo build --release --manifest-path crates/rapidon-ffi/Cargo.toml
g++ -std=c++20 -Icpp/include -Icrates/rapidon-ffi/include \
    cpp/examples/http_get.cpp \
    -Lcrates/rapidon-ffi/target/release -lrapidon \
    -Wl,-rpath,"$PWD/crates/rapidon-ffi/target/release" \
    -o /tmp/http_get
```

## Test

```sh
cpp/tests/run_tests.sh            # starts the local test server itself
# or, with the server already running on :8931:
ctest --test-dir cpp/build --output-on-failure
```

The C++ test covers: version/ABI, GET status+headers+body, custom
request headers echoed by the server, POST JSON, HTTP 404 without
throwing, cookie jar replay, invalid-URL error code, per-request
timeout error code, capture count + HAR 1.2 export + clear,
capture-disabled error code, unreachable-proxy error (proving there is
no silent direct fallback — the target server is reachable directly),
and invalid proxy scheme rejected at create time. The C smoke test
covers create/GET/POST/capture/HAR/error/destroy in pure C11.

## Use (C++)

```cpp
#include "rapidon/rapidon.hpp"

rapidon::Client client;
auto resp = client.get("http://127.0.0.1:8931/health");
if (resp.ok()) std::cout << resp.text();

rapidon::ClientOptions opts;
opts.proxy_url = "socks5h://127.0.0.1:1080";  // unreachable = throw
opts.enable_capture = true;
opts.timeout = std::chrono::seconds(10);
rapidon::Client capturing{opts};
capturing.post(url, R"({"a":1})", "application/json");
std::string har = capturing.export_har();     // HAR 1.2 JSON
```

## Use (C)

```c
#include "rapidon.h"

rapidon_client_t *client = NULL;
if (rapidon_client_create(NULL, &client) != RAPIDON_OK) { /* rapidon_last_error() */ }

rapidon_response_t *resp = NULL;
if (rapidon_client_get(client, "http://127.0.0.1:8931/health", &resp) == RAPIDON_OK) {
    const uint8_t *body; size_t len;
    rapidon_response_body(resp, &body, &len);
    /* ... */
    rapidon_response_destroy(resp);
}
rapidon_client_destroy(client);
```

## Ownership, errors, threading

The full contract is documented at the top of `rapidon.h`. In short:

- Inputs (options/request/headers/body/URLs) are **borrowed** and
  copied during the call.
- `rapidon_client_t*` / `rapidon_response_t*` are **owned** by the
  caller, released once with the matching `*_destroy()` (NULL-safe).
- Response accessors return **borrowed** pointers valid until the
  response is destroyed.
- `rapidon_client_export_har()` returns an **owned** string released
  with `rapidon_string_free()` (not `free()`).
- `rapidon_version()` / `rapidon_status_string()` are static;
  `rapidon_last_error()` is thread-local borrowed, valid until the
  next `rapidon_*` call on that thread, never NULL.
- Every fallible call returns a `rapidon_status_t`; on failure outputs
  are NULL/0 and `rapidon_last_error()` explains. HTTP error statuses
  (404/500) are **not** library errors. A configured-but-unreachable
  proxy **is** an error — never a silent direct fallback.
- The C++ wrapper throws `rapidon::Error` (with `.code()`) instead.
- `send/get/post` are **synchronous/blocking** and thread-safe on a
  shared client; do not call them from an async-runtime worker thread
  that must not block. `rapidon_client_send_async()` /
  `rapidon_client_get_async()` (C) and `Client::send_async()` /
  `get_async()` / `post_async()` returning `std::future<Response>`
  (C++) queue the request on the library runtime instead: the
  request is deep-copied before returning, completion fires exactly
  once on a library worker thread, and validation errors still
  return/throw synchronously.
- Graceful shutdown: `rapidon_client_inflight_count()` /
  `Client::inflight_count()` and `rapidon_client_shutdown()` /
  `Client::shutdown(timeout)` wait for in-flight work to drain;
  destroying a client also waits for pending async requests.
- Logging: nothing is printed by default. C consumers register
  `rapidon_set_log_callback()`; Rust embedders get `tracing` events.
- `rapidon_client_options_t` / `rapidon_request_t` are versioned by
  `struct_size` (initialise with `*_init()`); the library only reads
  fields that fit, so older smaller structs keep working.

## Install (development package)

```sh
cmake -S cpp -B cpp/build
cmake --build cpp/build
cmake --install cpp/build --prefix /path/to/prefix
```

Installs `librapidon.so` + `librapidon.a`, `include/rapidon.h`,
`include/rapidon/rapidon.hpp`, the example, and a CMake package
config. Consumers then need no Rust toolchain:

```cmake
find_package(rapidon REQUIRED)   # -DCMAKE_PREFIX_PATH=/path/to/prefix
target_link_libraries(my_app PRIVATE rapidon::cpp)      # C++20 wrapper
target_link_libraries(my_c_app PRIVATE rapidon::rapidon) # C ABI only
# -DRAPIDON_LINK_STATIC=ON selects the static library instead of shared
```

The `rapidon` CLI (`rapidon get/post/driver/version`) is built from
the same crate: `cargo build --release -p rapidon-ffi` produces
`target/release/rapidon` next to the library.

## Measured sizes

Measured on x86_64 Linux, release profile `opt-level="s"`, fat LTO,
`codegen-units=1`, `strip=true` (Phase 6 build):

| Artifact | Bytes | MiB |
|---|---:|---:|
| `librapidon.so` (stripped, as built) | 4,057,856 | 3.87 |
| `librapidon.so` (unstripped, `strip=false`) | 10,340,992 | 9.86 |
| `librapidon.so` stripped, xz -9 | 1,469,784 | 1.40 |
| `librapidon.a` (as built) | 78,305,650 | 74.68 |
| `librapidon.a` xz -9 | 15,540,724 | 14.82 |
| `librapidon.a` after `objcopy --remove-section .llvmbc` | 40,917,082 | 39.02 |
| C++ test binary, static + `--gc-sections`, stripped | 4,047,976 | 3.86 |
| C++ test binary, static without `--gc-sections`, stripped | 8,218,592 | 7.84 |

The `.a` file itself is large because fat LTO embeds LLVM bitcode
(`.llvmbc`) for every crate; what lands in a consumer binary is the
~3.9 MiB row above. Notes:

- CMake adds `--gc-sections` automatically for static linking on
  Linux; without it the linker keeps whole archive objects and the
  binary roughly doubles.
- Do **not** run plain `strip` on `librapidon.a`: it removes the
  archive symbol index and the result no longer links. If you ship
  the `.a` and your consumers' linkers don't need LTO bitcode,
  `objcopy --remove-section .llvmbc librapidon.a` halves it
  (verified: the C++ test still links and passes 32/32 against the
  trimmed archive).
- The shared library exports exactly the 30 `rapidon_*` symbols (ABI 1.1) from
  `rapidon.h` and depends only on libc/libm/libgcc_s.

For scale: the RAPIDON engine driver (`rapidon-driver`, V8 included)
is 58,203,216 B no-render / 77,962,328 B with render — which is why
the engine is not linked here.
