# RAPIDON test server

Deterministic, stdlib-only local HTTP server for exercising rapidon-driver,
the Python SDK and the HTTP framework. No external network, nothing to
install (stock Python 3.9+).

## Run

```bash
python3 server.py                 # http://127.0.0.1:8931
python3 server.py --port 9000 --verbose
RAPIDON_TESTSERVER_PORT=9000 python3 server.py
```

> On this VM the system Python stdlib is stripped (`http.server` missing).
> Prefix with the restored stdlib:
> `PYTHONPATH=~/workspace/tools/python-stdlib/usr/lib/python3.12 python3 server.py`
> (verified working; not needed on a normal Python install / Termux).

Demo login: username `demo`, password `rapidon`.

## Routes

| Route | What it proves |
|---|---|
| `GET /` | Index, title `RAPIDON Test Index`, links |
| `GET /js` | JS mutates DOM on click (`#mutate-btn` → heading `After JS`); `#fetch-btn` fetches `/api/items` |
| `GET /spa` | Client-side hash routing (`#/home`, `#/items`, `#/about`) + `fetch` |
| `GET /login`, `POST /login` | Form login, sets HttpOnly `rapidon_session` cookie, 302 → `/protected`; wrong password → 401 |
| `GET /protected` | 302 → `/login` without session cookie; `Welcome, demo` with it |
| `GET /logout` | Clears session cookie |
| `GET /elements` | Locator targets: id/name/class/tag/link text/partial link text/xpath (`#xpath-target`), hidden, disabled, checkbox, radio, select, textarea, click counter |
| `GET /api/items` | JSON API (`count: 3`) |
| `GET/POST /api/echo` | Echoes method, query, JSON body |
| `GET/POST /api/xhr` | XHR/fetch endpoint, echoes `X-Requested-With` |
| `POST /form-echo` | Echoes urlencoded form fields as JSON |
| `GET /redirect/1` → `/2` → `/3` → `/redirect/final` | Redirect chain |
| `GET /redirect?to=/js&code=301` | Single configurable redirect |
| `GET /set-cookie?name=x&value=y` | `Set-Cookie` |
| `GET /cookies` | Echoes request cookies as JSON |
| `GET /headers` | Echoes request headers as JSON |
| `GET /gzip` | `Content-Encoding: gzip` JSON body |
| `GET /slow?seconds=2` | Deliberate delay (capped at 10s) for timeout tests |
| `GET /status/<code>` | Arbitrary status code |
| `GET /frames` | Two same-origin iframes (`frameA` → `/frame-inner` with a nested `/frame-nested`, `frameB` → `/frame-inner2`) |
| `GET /frames-xorigin` | Iframe to the other loopback hostname (cross-origin) |
| `GET /alerts` | alert/confirm/prompt buttons + `#result` |
| `GET /upload`, `POST /upload-echo` | File inputs (single + multiple), multipart echo of filename/size/content |
| `GET /actions` | Hover box, HTML5 drag source/drop zone, click area (offset/context/dblclick), key input logger |
| `GET /delayed` | `#delayed-el` appears after 800 ms (implicit-wait polling) |
| `GET /windows` | `target=_blank` link + `window.open` button |
| `GET /shadow` | Open shadow root (button/span) + closed shadow root |
| `GET /states` | Displayed/enabled/selected/rect/attribute/property targets |
| `GET /print` | Print-to-PDF target page |
| `GET /capture-matrix` | CSS/JS subresources, fetch/XHR/POST-form/redirect buttons, WS echo button, download link (D20) |
| `GET /assets/app.css`, `/assets/app.js`, `/assets/logo.svg`, `/assets/pixel.png` | Subresource assets |
| `GET /react`, `/react/items`, `/react/about` | React-like SPA fixture (component state, controlled input, pushState routing, effect fetch) — structural simulation, plain JS, no React code/CDN (K2) |
| `GET /next`, `/next/items`, `/next/about`, `/_next/static/chunks/main.js`, `/_next/data/<build>/<page>.json` | Next-like SSR fixture (`__NEXT_DATA__`, hydration, Link client nav) — structural simulation (K2) |
| `GET /websocket`, `ws://…/ws/echo` | WebSocket page + real RFC 6455 echo (welcome frame, text/binary echo, ping→pong, close handshake, fragmentation) (K3) |
| `GET /download/small.txt` | Small attachment download |
| `GET /download/large?bytes=&chunk=&delay_ms=`, `/stream/large` | Large deterministic streaming body (byte i = i % 251), flushed chunks (K4) |
| `GET /health` | `{"ok": true}` readiness probe |

Unknown paths return `404 {"error": "not found", ...}`. CORS is permissive
(`Access-Control-Allow-Origin: *`) so in-page `fetch` never blocks a test.
