# rapidon-ffi

RAPIDON's stable C ABI (`librapidon`, cdylib + staticlib + rlib) and the
`rapidon` command-line tool: HTTP client (synchronous + callback-async)
plus optional traffic capture with HAR 1.2 export, built on
`rapidon-network` + `rapidon-capture`.

The Obscura/V8 browser engine is deliberately **not** linked, so HTTP/HAR
consumers never pay for V8. The C ABI contract (ownership, errors,
threading, struct versioning) is `include/rapidon.h`, shipped in this
package. A header-only C++20 RAII wrapper lives in the RAPIDON
repository under `cpp/`.

## License

MIT OR Apache-2.0 (see `LICENSE-MIT` / `LICENSE-APACHE`).

Developer: AHMED ALHRRANI — https://t.me/maho_s9
