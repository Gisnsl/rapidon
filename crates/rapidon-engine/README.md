# rapidon-engine

RAPIDON's Engine Adapter: RAPIDON's own Browser/Page/Element API over the
vendored Obscura headless-browser engine (Apache-2.0), isolating the rest
of RAPIDON from engine internals. Navigation, JavaScript execution, DOM
locators, cookies/storage, dialogs, network capture callbacks into
`rapidon-capture`, and (with the default `render` feature) screenshot /
layout geometry.

This crate is part of the RAPIDON workspace. Its engine dependency is a
vendored, patched Obscura tree; see the RAPIDON repository's
`docs/PUBLISHING.md` for the crates.io status of the vendored
`obscura-*` crates before depending on a published build.

## License

MIT OR Apache-2.0 (see `LICENSE-MIT` / `LICENSE-APACHE`).

Developer: AHMED ALHRRANI — https://t.me/maho_s9
