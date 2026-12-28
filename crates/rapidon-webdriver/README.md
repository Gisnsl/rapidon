# rapidon-webdriver

`rapidon-driver`: RAPIDON's own W3C WebDriver server over
`rapidon-engine`. No Selenium wrapper, no ChromeDriver, no external
Chromium process, no Node.js at runtime. The same process also serves
WebDriver BiDi and RAPIDON's own CDP endpoint over the same sessions.

```bash
rapidon-driver --port 4444                      # loopback by default
rapidon-driver --port 4444 --allow-private-network   # local testing
rapidon-driver --port 4444 --proxy socks5://127.0.0.1:1080
```

Multiple concurrent sessions (max 64), multiple windows per session,
Actions, frames, shadow DOM, alerts, file upload/download, virtual
authenticator, and in-layer network capture with HAR 1.2 export.
Unsupported commands return an honest `unsupported operation` error;
capabilities always report `browserName: "rapidon"`.

Building without the default `render` feature
(`--no-default-features`) produces a much smaller binary and loses only
screenshot/print.

## License

MIT OR Apache-2.0 (see `LICENSE-MIT` / `LICENSE-APACHE`).

Developer: AHMED ALHRRANI — https://t.me/maho_s9
