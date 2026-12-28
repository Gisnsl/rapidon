#!/usr/bin/env python3
"""RAPIDON local test server.

Stdlib-only HTTP server used to exercise rapidon-driver, the Python SDK
(``rapidon.get``) and any other RAPIDON client against deterministic local pages.
No external network, no third-party packages.

Run:
    python3 server.py [--host 127.0.0.1] [--port 8931]

Demo login credentials: username ``demo`` / password ``rapidon``.
"""
from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import struct
import html
import json
import os
import re
import secrets
import socket
import time
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

DEMO_USER = "demo"
DEMO_PASSWORD = "rapidon"
SESSION_COOKIE = "rapidon_session"

# token -> username ; in-memory only, this is a test fixture.
SESSIONS: dict[str, str] = {}

INDEX_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>RAPIDON Test Index</title></head>
<body>
<h1 id="main-heading">RAPIDON Test Server</h1>
<p class="intro">Deterministic local pages for RAPIDON driver/SDK tests.</p>
<nav>
  <a href="/js">JavaScript DOM page</a>
  <a href="/spa">SPA page</a>
  <a href="/login">Login page</a>
  <a href="/elements">Elements page</a>
  <a href="/frames">Frames page</a>
  <a href="/alerts">Alerts page</a>
  <a href="/upload">Upload page</a>
  <a href="/actions">Actions page</a>
  <a href="/delayed">Delayed page</a>
  <a href="/windows">Windows page</a>
  <a href="/shadow">Shadow page</a>
  <a href="/api/items">JSON API</a>
  <a href="/react">React-like SPA</a>
  <a href="/next">Next-like SSR</a>
  <a href="/websocket">WebSocket page</a>
  <a href="/capture-matrix">Capture matrix</a>
</nav>
</body></html>"""

JS_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>JS DOM Test</title></head>
<body>
<h1 id="heading">Before JS</h1>
<div id="target">initial</div>
<ul id="list"></ul>
<button id="mutate-btn" onclick="mutate()">Mutate DOM</button>
<button id="fetch-btn" onclick="loadData()">Load via fetch</button>
<div id="fetch-result">not loaded</div>
<script>
function mutate() {
  document.getElementById('heading').textContent = 'After JS';
  document.getElementById('target').textContent = 'mutated';
  var li = document.createElement('li');
  li.className = 'item';
  li.textContent = 'added item';
  document.getElementById('list').appendChild(li);
}
function loadData() {
  fetch('/api/items').then(function(r){ return r.json(); }).then(function(data){
    document.getElementById('fetch-result').textContent =
      'items:' + data.items.length;
  });
}
document.getElementById('target').setAttribute('data-js-ran', 'yes');
</script>
</body></html>"""

SPA_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>SPA Test</title></head>
<body>
<h1 id="spa-heading">SPA Home</h1>
<nav>
  <a href="#/home" id="nav-home">Home</a>
  <a href="#/items" id="nav-items">Items</a>
  <a href="#/about" id="nav-about">About</a>
</nav>
<div id="view">home view</div>
<script>
function render() {
  var route = location.hash || '#/home';
  var view = document.getElementById('view');
  if (route === '#/items') {
    view.textContent = 'loading items';
    fetch('/api/items').then(function(r){ return r.json(); }).then(function(d){
      view.textContent = 'items view: ' + d.items.map(function(i){return i.name;}).join(',');
    });
  } else if (route === '#/about') {
    view.textContent = 'about view';
  } else {
    view.textContent = 'home view';
  }
  document.getElementById('spa-heading').textContent = 'SPA ' + route.slice(2);
}
window.addEventListener('hashchange', render);
render();
</script>
</body></html>"""

LOGIN_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Login</title></head>
<body>
<h1 id="login-heading">Login</h1>
{error}
<form id="login-form" method="post" action="/login">
  <label>Username <input id="username" name="username" type="text"></label>
  <label>Password <input id="password" name="password" type="password"></label>
  <button id="login-btn" type="submit">Sign in</button>
</form>
</body></html>"""

ELEMENTS_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Elements Test</title></head>
<body>
<h1 id="elements-heading">Elements</h1>
<input id="text-input" name="text_input" class="field primary" type="text" value="preset">
<input name="only-by-name" class="field" type="text">
<div class="box highlight" data-role="box">Box One</div>
<div class="box" data-role="box">Box Two</div>
<span id="xpath-target">XPath Target Text</span>
<a href="/js" id="js-link">Go to JS page</a>
<a href="/spa">Another Link Text Here</a>
<button id="counter-btn" onclick="bump()">Count</button>
<span id="counter">0</span>
<button id="disabled-btn" disabled>Disabled</button>
<div id="hidden-div" style="display:none">Hidden</div>
<label><input id="agree" type="checkbox"> Agree</label>
<label><input id="choice-a" type="radio" name="choice" value="a" checked> A</label>
<label><input id="choice-b" type="radio" name="choice" value="b"> B</label>
<select id="color" name="color">
  <option value="red">Red</option>
  <option value="green" selected>Green</option>
</select>
<textarea id="notes" name="notes">initial notes</textarea>
<script>
var n = 0;
function bump() { n += 1; document.getElementById('counter').textContent = String(n); }
</script>
</body></html>"""


FRAMES_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Frames Test</title></head>
<body>
<h1 id="frames-heading">Frames Test</h1>
<iframe id="frame-a" name="frameA" src="/frame-inner" width="400" height="200"></iframe>
<iframe id="frame-b" name="frameB" src="/frame-inner2" width="400" height="200"></iframe>
</body></html>"""

FRAME_INNER_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Inner Frame</title></head>
<body>
<h1 id="inner-heading">Inner Frame Heading</h1>
<button id="inner-btn" onclick="document.getElementById('inner-heading').textContent='Inner Clicked'">Inner Button</button>
<input id="inner-input" type="text" value="">
<iframe id="nested-frame" name="nestedFrame" src="/frame-nested" width="300" height="120"></iframe>
</body></html>"""

FRAME_INNER2_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Second Frame</title></head>
<body><h1 id="second-heading">Second Frame Heading</h1></body></html>"""

FRAME_NESTED_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Nested Frame</title></head>
<body><span id="nested-text">Nested Frame Text</span></body></html>"""

# Cross-origin frame: same server, other loopback hostname (127.0.0.1 vs
# localhost are different origins). The script builds the URL from the
# current location so the fixture works on any port.
FRAMES_XORIGIN_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Cross Origin Frames</title></head>
<body>
<h1 id="xo-heading">Cross Origin Frames</h1>
<script>
var other = location.hostname === 'localhost' ? '127.0.0.1' : 'localhost';
var f = document.createElement('iframe');
f.id = 'xo-frame'; f.name = 'xoFrame';
f.src = location.protocol + '//' + other + ':' + location.port + '/frame-inner';
document.body.appendChild(f);
</script>
</body></html>"""

ALERTS_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Alerts Test</title></head>
<body>
<h1 id="alerts-heading">Alerts Test</h1>
<button id="alert-btn" onclick="alert('Hello Alert'); document.getElementById('result').textContent='alert done'">Alert</button>
<button id="confirm-btn" onclick="var r = confirm('Proceed?'); document.getElementById('result').textContent = r ? 'confirmed' : 'cancelled'">Confirm</button>
<button id="prompt-btn" onclick="var r = prompt('Your name?', 'default-name'); document.getElementById('result').textContent = 'prompt:' + r">Prompt</button>
<div id="result">none</div>
</body></html>"""

UPLOAD_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Upload Test</title></head>
<body>
<h1 id="upload-heading">Upload Test</h1>
<form id="upload-form" method="post" action="/upload-echo" enctype="multipart/form-data">
  <input id="file-input" name="upload" type="file">
  <input id="file-multi" name="uploads" type="file" multiple>
  <button id="upload-btn" type="submit">Upload</button>
</form>
<div id="file-info">no file</div>
<script>
document.getElementById('file-input').addEventListener('change', function() {
  var f = this.files && this.files[0];
  document.getElementById('file-info').textContent =
    f ? ('file:' + f.name + ':' + f.size + ':' + f.type) : 'no file';
});
</script>
</body></html>"""

ACTIONS_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Actions Test</title>
<style>
#hover-box { width: 200px; height: 60px; background: #dde; }
#drag-src { width: 100px; height: 40px; background: #dfd; }
#drop-zone { width: 200px; height: 80px; background: #fdd; }
#click-area { width: 300px; height: 100px; background: #eef; }
</style></head>
<body>
<h1 id="actions-heading">Actions Test</h1>
<div id="hover-box">hover me</div>
<div id="hover-result">not hovered</div>
<div id="drag-src" draggable="true">drag me</div>
<div id="drop-zone">drop here</div>
<div id="dnd-result">no drop</div>
<div id="click-area">click area</div>
<div id="click-result">no click</div>
<input id="key-input" type="text" value="">
<div id="key-result">no key</div>
<script>
var hover = document.getElementById('hover-box');
hover.addEventListener('mouseenter', function() {
  document.getElementById('hover-result').textContent = 'hovered';
});
hover.addEventListener('mouseover', function() {
  document.getElementById('hover-result').textContent = 'hovered';
});
var src = document.getElementById('drag-src');
var zone = document.getElementById('drop-zone');
src.addEventListener('dragstart', function(e) {
  if (e.dataTransfer) e.dataTransfer.setData('text/plain', 'drag-payload');
  document.getElementById('dnd-result').textContent = 'dragging';
});
zone.addEventListener('dragover', function(e) { e.preventDefault(); });
zone.addEventListener('drop', function(e) {
  e.preventDefault();
  var data = e.dataTransfer ? e.dataTransfer.getData('text/plain') : '';
  document.getElementById('dnd-result').textContent = 'dropped:' + data;
});
src.addEventListener('pointerdown', function() {
  document.getElementById('dnd-result').textContent = 'pointerdown';
});
zone.addEventListener('pointerup', function() {
  if (document.getElementById('dnd-result').textContent === 'pointerdown')
    document.getElementById('dnd-result').textContent = 'pointer-dropped';
});
var area = document.getElementById('click-area');
area.addEventListener('click', function(e) {
  var r = area.getBoundingClientRect();
  document.getElementById('click-result').textContent =
    'click:' + Math.round(e.clientX - r.left) + ',' + Math.round(e.clientY - r.top)
    + ':button' + e.button;
});
area.addEventListener('contextmenu', function(e) {
  e.preventDefault();
  document.getElementById('click-result').textContent = 'contextmenu';
});
area.addEventListener('dblclick', function() {
  document.getElementById('click-result').textContent = 'dblclick';
});
var keyInput = document.getElementById('key-input');
keyInput.addEventListener('keydown', function(e) {
  document.getElementById('key-result').textContent =
    'keydown:' + e.key + ':' + (e.code || '') +
    (e.shiftKey ? ':shift' : '') + (e.ctrlKey ? ':ctrl' : '');
});
</script>
</body></html>"""

DELAYED_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Delayed Test</title></head>
<body>
<h1 id="delayed-heading">Delayed Test</h1>
<div id="container"></div>
<script>
setTimeout(function() {
  var d = document.createElement('div');
  d.id = 'delayed-el';
  d.textContent = 'Delayed Element';
  document.getElementById('container').appendChild(d);
}, 800);
</script>
</body></html>"""

WINDOWS_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Windows Test</title></head>
<body>
<h1 id="windows-heading">Windows Test</h1>
<a href="/js" id="blank-link" target="_blank">Open JS in new window</a>
<button id="open-btn" onclick="window.open('/elements', '_blank')">Open Elements</button>
<a href="/elements" id="normal-link">Normal link</a>
</body></html>"""

SHADOW_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Shadow Test</title></head>
<body>
<h1 id="shadow-heading">Shadow Test</h1>
<div id="shadow-host"></div>
<div id="closed-host"></div>
<div id="shadow-result">none</div>
<script>
var root = document.getElementById('shadow-host').attachShadow({mode: 'open'});
root.innerHTML = '<button id="shadow-btn">Shadow Button</button>' +
                 '<span id="shadow-span">Shadow Text</span>';
root.querySelector('#shadow-btn').addEventListener('click', function() {
  document.getElementById('shadow-result').textContent = 'shadow clicked';
});
// Not `var closed`: window.closed is a readonly accessor, so the
// assignment silently fails and the children are never created.
var closedRoot = document.getElementById('closed-host').attachShadow({mode: 'closed'});
closedRoot.innerHTML = '<span id="closed-span">Closed Text</span>';
</script>
</body></html>"""

PRINT_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Print Test</title></head>
<body>
<h1 id="print-heading">Print Test Heading</h1>
<p>Deterministic page for print-to-PDF checks.</p>
</body></html>"""

STATES_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>States Test</title></head>
<body>
<h1 id="states-heading">States Test</h1>
<div id="visible-div" style="width:120px;height:40px">Visible</div>
<div id="display-none" style="display:none">Display None</div>
<div id="visibility-hidden" style="visibility:hidden">Visibility Hidden</div>
<input id="readonly-input" type="text" value="ro" readonly>
<input id="enabled-input" type="text" value="en">
<button id="enabled-btn">Enabled</button>
<fieldset disabled><button id="fieldset-btn">Fieldset Disabled</button></fieldset>
<input id="checked-box" type="checkbox" checked>
<input id="unchecked-box" type="checkbox">
<select id="state-select">
  <option value="a">Alpha</option>
  <option value="b" selected>Beta</option>
</select>
<a id="state-link" href="/js">State Link</a>
</body></html>"""


# ---------------------------------------------------------------------------
# Round 5 (agent G) fixtures: assets, capture matrix, React-like and
# Next-like SPAs, WebSocket page, large streaming download.
# React/Next fixtures are *structural* simulations (component state,
# client routing, __NEXT_DATA__ hydration payload, _next static/data
# routes) built with plain JS: no React/Next code is vendored and no
# CDN is contacted, so tests stay deterministic and offline. They
# prove RAPIDON drives apps shaped like React/Next output; they do
# not claim to run the real frameworks.
# ---------------------------------------------------------------------------

APP_CSS = """/* rapidon capture-matrix stylesheet */
#matrix-heading { color: rgb(10, 20, 30); }
.matrix-box { width: 120px; height: 40px; }
"""

APP_JS = """// rapidon capture-matrix script
window.__matrixScriptLoaded = true;
document.addEventListener('DOMContentLoaded', function() {
  var el = document.getElementById('script-result');
  if (el) el.textContent = 'script loaded';
});
"""

LOGO_SVG = ('<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">'
            '<rect width="8" height="8" fill="#0a141e"/></svg>')

# 1x1 transparent PNG.
PIXEL_PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=")

CAPTURE_MATRIX_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Capture Matrix</title>
<link rel="stylesheet" href="/assets/app.css">
<script src="/assets/app.js"></script>
</head>
<body>
<h1 id="matrix-heading">Capture Matrix</h1>
<div id="script-result">script pending</div>
<img id="matrix-img" src="/assets/logo.svg" alt="logo">
<img id="matrix-png" src="/assets/pixel.png" alt="pixel">
<button id="fetch-btn">Fetch JSON</button>
<button id="xhr-btn">XHR JSON</button>
<button id="post-btn">POST form</button>
<button id="redirect-btn">Fetch redirect</button>
<button id="ws-btn">WebSocket echo</button>
<a id="download-link" href="/download/small.txt" download="small.txt">Download small</a>
<div id="fetch-result">fetch pending</div>
<div id="xhr-result">xhr pending</div>
<div id="post-result">post pending</div>
<div id="redirect-result">redirect pending</div>
<div id="ws-result">ws pending</div>
<script>
document.getElementById('fetch-btn').addEventListener('click', function() {
  fetch('/api/items', {headers: {'X-Matrix': 'fetch'}})
    .then(function(r) { return r.json(); })
    .then(function(d) {
      document.getElementById('fetch-result').textContent = 'fetch:' + d.count;
    });
});
document.getElementById('xhr-btn').addEventListener('click', function() {
  var xhr = new XMLHttpRequest();
  xhr.open('GET', '/api/xhr');
  xhr.setRequestHeader('X-Requested-With', 'XMLHttpRequest');
  xhr.onload = function() {
    var d = JSON.parse(xhr.responseText);
    document.getElementById('xhr-result').textContent = 'xhr:' + d.xhr;
  };
  xhr.send();
});
document.getElementById('post-btn').addEventListener('click', function() {
  fetch('/form-echo', {method: 'POST',
    headers: {'Content-Type': 'application/x-www-form-urlencoded'},
    body: 'name=rapidon&mode=matrix'})
    .then(function(r) { return r.json(); })
    .then(function(d) {
      document.getElementById('post-result').textContent =
        'post:' + d.form.name + ':' + d.form.mode;
    });
});
document.getElementById('redirect-btn').addEventListener('click', function() {
  fetch('/redirect?to=/api/items&code=302')
    .then(function(r) { return r.json(); })
    .then(function(d) {
      document.getElementById('redirect-result').textContent =
        'redirect:' + d.count;
    });
});
document.getElementById('ws-btn').addEventListener('click', function() {
  var ws = new WebSocket('ws://' + location.host + '/ws/echo');
  ws.onopen = function() { ws.send('matrix-hello'); };
  ws.onmessage = function(ev) {
    if (ev.data === 'welcome') return;  // server greeting frame
    document.getElementById('ws-result').textContent = 'ws:' + ev.data;
    ws.close();
  };
  ws.onerror = function() {
    document.getElementById('ws-result').textContent = 'ws:error';
  };
});
</script>
</body></html>"""

REACT_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>React-like App</title></head>
<body>
<div id="root"></div>
<script>
// Minimal component model in the shape of a React app: a root
// component with useState-like hooks, re-render on state change,
// controlled input, effect fetch, and client-side routing via
// history.pushState. Plain JS simulation; no React code.
var hooks = [], hookIndex = 0;
function useState(initial) {
  var i = hookIndex++;
  if (hooks[i] === undefined) hooks[i] = initial;
  return [hooks[i], function(v) {
    hooks[i] = (typeof v === 'function') ? v(hooks[i]) : v;
    render();
  }];
}
function App() {
  hookIndex = 0;
  var countState = useState(0), count = countState[0], setCount = countState[1];
  var nameState = useState(''), name = nameState[0], setName = nameState[1];
  var routeState = useState(location.pathname), route = routeState[0], setRoute = routeState[1];
  var itemsState = useState(null), items = itemsState[0], setItems = itemsState[1];
  window.__reactSetCount = setCount;
  var view = '';
  if (route === '/react/items') {
    view = '<div id="react-view">items view: ' +
      (items ? items.join(',') : 'loading') + '</div>';
    if (!items && !window.__reactFetching) {
      window.__reactFetching = true;
      fetch('/api/items').then(function(r) { return r.json(); })
        .then(function(d) {
          setItems(d.items.map(function(i) { return i.name; }));
        });
    }
  } else if (route === '/react/about') {
    view = '<div id="react-view">about view</div>';
  } else {
    view = '<div id="react-view">home view</div>';
  }
  return '<h1 id="react-heading">React-like App</h1>' +
    '<nav><a href="/react" id="react-nav-home">Home</a> ' +
    '<a href="/react/items" id="react-nav-items">Items</a> ' +
    '<a href="/react/about" id="react-nav-about">About</a></nav>' +
    view +
    '<button id="react-counter">Count: ' + count + '</button>' +
    '<input id="react-name" value="' + name + '" placeholder="name">' +
    '<div id="react-greeting">Hello, ' + (name || 'stranger') + '</div>';
}
function render() {
  document.getElementById('root').innerHTML = App();
}
document.getElementById('root').addEventListener('click', function(ev) {
  if (ev.target.id === 'react-counter') {
    window.__reactSetCount(function(c) { return c + 1; });
  }
});
document.getElementById('root').addEventListener('click', function(ev) {
  var pages = {'react-nav-home': '/react', 'react-nav-items': '/react/items',
               'react-nav-about': '/react/about'};
  if (pages[ev.target.id]) {
    ev.preventDefault();
    history.pushState({}, '', pages[ev.target.id]);
    hooks[2] = pages[ev.target.id];
    render();
  }
});
document.getElementById('root').addEventListener('input', function(ev) {
  if (ev.target.id === 'react-name') {
    hooks[1] = ev.target.value;
    document.getElementById('react-greeting').textContent =
      'Hello, ' + (ev.target.value || 'stranger');
  }
});
window.addEventListener('popstate', function() {
  hooks[2] = location.pathname;
  render();
});
render();
window.__reactHydrated = true;
</script>
</body></html>"""

NEXT_BUILD_ID = "rapidon-test-build"

def _next_html(page: str, props: dict) -> bytes:
    data = json.dumps({"props": {"pageProps": props}, "page": page,
                       "buildId": NEXT_BUILD_ID})
    body = f"""<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Next-like {page}</title>
<link rel="preload" href="/_next/static/chunks/main.js" as="script">
</head>
<body>
<div id="__next">
<h1 id="next-heading">Next-like {page}</h1>
<nav><a href="/next" id="next-nav-home">Home</a>
<a href="/next/items" id="next-nav-items">Items</a>
<a href="/next/about" id="next-nav-about">About</a></nav>
<div id="next-view">{html.escape(str(props.get('message', '')))}</div>
<button id="next-counter">Count: 0</button>
</div>
<script id="__NEXT_DATA__" type="application/json">{data}</script>
<script src="/_next/static/chunks/main.js"></script>
</body></html>"""
    return body.encode("utf-8")

NEXT_MAIN_JS = """// Next-like client runtime (structural simulation, plain JS):
// reads __NEXT_DATA__, marks hydration, intercepts Link clicks and
// fetches the page-props JSON from /_next/data/<buildId>/<page>.json.
(function() {
  var data = JSON.parse(document.getElementById('__NEXT_DATA__').textContent);
  window.__NEXT_DATA__ = data;
  window.__nextHydrated = true;
  document.getElementById('next-heading').textContent += ' (hydrated)';
  var count = 0;
  document.getElementById('next-counter').addEventListener('click', function() {
    count += 1;
    this.textContent = 'Count: ' + count;
  });
  function navigate(page) {
    var name = page === '/next' ? 'index' : page.replace('/next/', '');
    fetch('/_next/data/' + data.buildId + '/' + name + '.json')
      .then(function(r) { return r.json(); })
      .then(function(d) {
        document.getElementById('next-view').textContent =
          d.pageProps.message;
        history.pushState({}, '', page);
      });
  }
  ['home', 'items', 'about'].forEach(function(name) {
    var link = document.getElementById('next-nav-' + name);
    if (link) link.addEventListener('click', function(ev) {
      ev.preventDefault();
      navigate(name === 'home' ? '/next' : '/next/' + name);
    });
  });
})();
"""

WEBSOCKET_HTML = """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>WebSocket Test</title></head>
<body>
<h1 id="ws-heading">WebSocket Test</h1>
<input id="ws-input" type="text" value="hello-rapidon">
<button id="ws-connect-btn">Connect</button>
<button id="ws-send-btn">Send</button>
<button id="ws-close-btn">Close</button>
<div id="ws-status">closed</div>
<div id="ws-messages"></div>
<script>
var ws = null;
function log(line) {
  var box = document.getElementById('ws-messages');
  box.textContent += line + '\\n';
}
document.getElementById('ws-connect-btn').addEventListener('click', function() {
  ws = new WebSocket('ws://' + location.host + '/ws/echo');
  ws.onopen = function() {
    document.getElementById('ws-status').textContent = 'open';
    log('open');
  };
  ws.onmessage = function(ev) { log('message:' + ev.data); };
  ws.onclose = function(ev) {
    document.getElementById('ws-status').textContent = 'closed:' + ev.code;
    log('close:' + ev.code);
  };
  ws.onerror = function() { log('error'); };
});
document.getElementById('ws-send-btn').addEventListener('click', function() {
  if (ws && ws.readyState === 1) {
    ws.send(document.getElementById('ws-input').value);
  }
});
document.getElementById('ws-close-btn').addEventListener('click', function() {
  if (ws) ws.close(1000, 'done');
});
</script>
</body></html>"""


def _page(title: str, body: str) -> bytes:
    return (
        f'<!DOCTYPE html><html lang="en"><head><meta charset="utf-8">'
        f"<title>{html.escape(title)}</title></head><body>{body}</body></html>"
    ).encode("utf-8")


class Handler(BaseHTTPRequestHandler):
    server_version = "RapidonTestServer/1.0"
    protocol_version = "HTTP/1.1"

    # -- helpers ---------------------------------------------------------
    def log_message(self, fmt, *args):  # noqa: A003 - stdlib signature
        if getattr(self.server, "verbose", False):
            super().log_message(fmt, *args)

    def _send(self, status, body: bytes, content_type="text/html; charset=utf-8",
              extra_headers=None):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Access-Control-Allow-Origin", "*")
        for k, v in (extra_headers or []):
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def _json(self, status, obj, extra_headers=None):
        self._send(status, json.dumps(obj).encode("utf-8"),
                   "application/json", extra_headers)

    def _redirect(self, location, status=302, extra_headers=None):
        self._send(status, b"", extra_headers=[("Location", location)]
                   + list(extra_headers or []))

    def _read_body(self) -> bytes:
        length = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(length) if length > 0 else b""

    def _cookies(self) -> dict[str, str]:
        raw = self.headers.get("Cookie") or ""
        jar = SimpleCookie()
        try:
            jar.load(raw)
        except Exception:
            return {}
        return {k: morsel.value for k, morsel in jar.items()}

    def _current_user(self):
        token = self._cookies().get(SESSION_COOKIE)
        return SESSIONS.get(token) if token else None

    # -- routing ---------------------------------------------------------
    def do_GET(self):
        self._route()

    def do_POST(self):
        self._route()

    def do_PUT(self):
        self._route()

    def do_DELETE(self):
        self._route()

    def do_HEAD(self):
        self._route()

    def do_OPTIONS(self):
        self._send(204, b"", extra_headers=[
            ("Access-Control-Allow-Methods", "GET,POST,PUT,DELETE,OPTIONS"),
            ("Access-Control-Allow-Headers", "Content-Type, X-Requested-With"),
        ])

    def _route(self):
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"
        query = {k: v[0] for k, v in parse_qs(parsed.query).items()}
        method = self.command

        if path == "/health":
            return self._json(200, {"ok": True, "service": "rapidon-testserver"})
        if path == "/":
            return self._send(200, INDEX_HTML.encode())
        if path == "/js":
            return self._send(200, JS_HTML.encode())
        if path == "/spa":
            return self._send(200, SPA_HTML.encode())
        if path == "/elements":
            return self._send(200, ELEMENTS_HTML.encode())
        if path == "/frames":
            return self._send(200, FRAMES_HTML.encode())
        if path == "/frame-inner":
            return self._send(200, FRAME_INNER_HTML.encode())
        if path == "/frame-inner2":
            return self._send(200, FRAME_INNER2_HTML.encode())
        if path == "/frame-nested":
            return self._send(200, FRAME_NESTED_HTML.encode())
        if path == "/frames-xorigin":
            return self._send(200, FRAMES_XORIGIN_HTML.encode())
        if path == "/alerts":
            return self._send(200, ALERTS_HTML.encode())
        if path == "/upload":
            return self._send(200, UPLOAD_HTML.encode())
        if path == "/upload-echo":
            return self._upload_echo()
        if path == "/actions":
            return self._send(200, ACTIONS_HTML.encode())
        if path == "/delayed":
            return self._send(200, DELAYED_HTML.encode())
        if path == "/windows":
            return self._send(200, WINDOWS_HTML.encode())
        if path == "/shadow":
            return self._send(200, SHADOW_HTML.encode())
        if path == "/print":
            return self._send(200, PRINT_HTML.encode())
        if path == "/states":
            return self._send(200, STATES_HTML.encode())
        if path == "/login":
            if method == "POST":
                return self._login_post()
            return self._send(200, LOGIN_HTML.format(error="").encode())
        if path == "/logout":
            token = self._cookies().get(SESSION_COOKIE)
            SESSIONS.pop(token, None)
            return self._redirect("/login", extra_headers=[
                ("Set-Cookie", f"{SESSION_COOKIE}=; Path=/; Max-Age=0")])
        if path == "/protected":
            user = self._current_user()
            if not user:
                return self._redirect("/login")
            return self._send(200, _page(
                "Protected",
                f'<h1 id="protected-heading">Protected area</h1>'
                f'<p id="welcome">Welcome, {html.escape(user)}</p>'
                f'<a href="/logout" id="logout-link">Logout</a>'))
        if path == "/api/items":
            return self._json(200, {"items": [
                {"id": 1, "name": "alpha"}, {"id": 2, "name": "beta"},
                {"id": 3, "name": "gamma"}], "count": 3})
        if path == "/api/echo":
            body = self._read_body()
            payload = None
            if body:
                try:
                    payload = json.loads(body)
                except ValueError:
                    payload = body.decode("utf-8", "replace")
            return self._json(200, {"method": method, "query": query,
                                    "json": payload,
                                    "content_type": self.headers.get("Content-Type")})
        if path == "/api/xhr":
            body = self._read_body()
            return self._json(200, {"xhr": True, "method": method,
                                    "body": body.decode("utf-8", "replace"),
                                    "x_requested_with":
                                        self.headers.get("X-Requested-With")})
        if path == "/form-echo":
            form = {k: v[0] for k, v in
                    parse_qs(self._read_body().decode("utf-8", "replace")).items()}
            return self._json(200, {"form": form})
        if path.startswith("/redirect/"):
            step = path.rsplit("/", 1)[-1]
            if step == "final":
                return self._send(200, _page(
                    "Redirect Final",
                    '<h1 id="final-heading">Redirect final</h1>'))
            try:
                n = int(step)
            except ValueError:
                return self._json(404, {"error": "not found", "path": path})
            nxt = "/redirect/final" if n >= 3 else f"/redirect/{n + 1}"
            return self._redirect(nxt)
        if path == "/redirect":
            return self._redirect(query.get("to", "/"),
                                  int(query.get("code", "302")))
        if path == "/set-cookie":
            name = query.get("name", "test_cookie")
            value = query.get("value", "test_value")
            return self._json(200, {"set": name, "value": value},
                              [("Set-Cookie", f"{name}={value}; Path=/")])
        if path == "/cookies":
            return self._json(200, {"cookies": self._cookies()})
        if path == "/headers":
            return self._json(200, {"headers": dict(self.headers.items())})
        if path == "/gzip":
            raw = json.dumps({"gzip": True,
                              "message": "compressed response"}).encode()
            return self._send(200, gzip.compress(raw), "application/json",
                              [("Content-Encoding", "gzip")])
        if path == "/slow":
            seconds = min(max(float(query.get("seconds", "2")), 0.0), 10.0)
            time.sleep(seconds)
            return self._json(200, {"slow": True, "seconds": seconds})
        if path.startswith("/status/"):
            try:
                code = int(path.rsplit("/", 1)[-1])
            except ValueError:
                code = 400
            return self._json(code, {"status": code})
        if path == "/assets/app.css":
            return self._send(200, APP_CSS.encode(), "text/css")
        if path == "/assets/app.js":
            return self._send(200, APP_JS.encode(),
                              "application/javascript")
        if path == "/assets/logo.svg":
            return self._send(200, LOGO_SVG.encode(), "image/svg+xml")
        if path == "/assets/pixel.png":
            return self._send(200, PIXEL_PNG, "image/png")
        if path == "/capture-matrix":
            return self._send(200, CAPTURE_MATRIX_HTML.encode())
        if path in ("/react", "/react/items", "/react/about"):
            return self._send(200, REACT_HTML.encode())
        if path == "/next":
            return self._send(200, _next_html(
                "/next", {"message": "next home props"}))
        if path == "/next/items":
            return self._send(200, _next_html(
                "/next/items", {"message": "next items props",
                                "items": ["alpha", "beta", "gamma"]}))
        if path == "/next/about":
            return self._send(200, _next_html(
                "/next/about", {"message": "next about props"}))
        if path == "/_next/static/chunks/main.js":
            return self._send(200, NEXT_MAIN_JS.encode(),
                              "application/javascript")
        if path.startswith("/_next/data/") and path.endswith(".json"):
            name = path.rsplit("/", 1)[-1][:-5]
            messages = {"index": "next home props",
                        "items": "next items props",
                        "about": "next about props"}
            if name in messages:
                return self._json(200, {"pageProps": {
                    "message": messages[name]}})
            return self._json(404, {"error": "not found", "path": path})
        if path == "/websocket":
            return self._send(200, WEBSOCKET_HTML.encode())
        if path == "/ws/echo":
            return self._websocket_echo()
        if path == "/download/small.txt":
            return self._send(
                200, b"rapidon small download\n", "text/plain",
                [("Content-Disposition",
                  'attachment; filename="small.txt"')])
        if path in ("/download/large", "/stream/large"):
            return self._large_stream(query, download=(
                path == "/download/large"))
        # K2 real React/Next fixtures (round5-l): actual React 18.3.1
        # + ReactDOM vendored under fixtures/react/, and a real
        # Next.js 14.2.35 static export under fixtures/next-real/
        # (source + build recipe in next-fixture/). All files are
        # local; nothing is fetched from a CDN at test time. The
        # older /react and /next structural simulations above are
        # unchanged for the tests that already depend on them.
        if path in ("/react-real", "/react-real/items",
                    "/react-real/about"):
            return self._fixture_file("react/index.html")
        if path.startswith("/fixtures/react/"):
            return self._fixture_file(
                "react/" + path[len("/fixtures/react/"):])
        if path == "/next-real" or path.startswith("/next-real/"):
            rel = path[len("/next-real"):].lstrip("/")
            if not rel:
                rel = "index.html"
            elif "." not in rel.rsplit("/", 1)[-1]:
                rel = rel + "/index.html"
            return self._fixture_file("next-real/" + rel)
        return self._json(404, {"error": "not found", "path": path,
                                "method": method})

    _FIXTURE_TYPES = {
        ".html": "text/html; charset=utf-8",
        ".js": "application/javascript",
        ".json": "application/json",
        ".css": "text/css",
        ".txt": "text/plain; charset=utf-8",
        ".svg": "image/svg+xml",
        ".png": "image/png",
        ".ico": "image/x-icon",
    }

    def _fixture_file(self, rel: str):
        """Serve one file from tests/testserver/fixtures/ (K2).

        Traversal-safe: the resolved path must stay inside the
        fixtures directory; anything else is a plain 404.
        """
        base = os.path.realpath(os.path.join(
            os.path.dirname(os.path.abspath(__file__)), "fixtures"))
        target = os.path.realpath(os.path.join(base, rel))
        if not (target == base or target.startswith(base + os.sep)) \
                or not os.path.isfile(target):
            return self._json(404, {"error": "not found", "path": rel})
        ext = os.path.splitext(target)[1].lower()
        with open(target, "rb") as fh:
            body = fh.read()
        return self._send(
            200, body,
            self._FIXTURE_TYPES.get(ext, "application/octet-stream"))


    # -- large streaming download (K4) ------------------------------------
    def _large_stream(self, query, download: bool):
        """Deterministic large body, written in flushed chunks.

        ``?bytes=N`` (default 8 MiB, capped 64 MiB), ``?chunk=N``
        (default 64 KiB), ``?delay_ms=N`` between chunks. Byte ``i``
        of the body is ``i % 251`` so clients can verify a checksum
        without storing the whole payload. Streaming is real: headers
        go out first, then each chunk is written and flushed.
        """
        total = min(max(int(query.get("bytes", str(8 * 1024 * 1024))), 0),
                    64 * 1024 * 1024)
        chunk = min(max(int(query.get("chunk", "65536")), 1024),
                    1024 * 1024)
        delay = min(max(float(query.get("delay_ms", "0")), 0.0), 100.0)
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(total))
        self.send_header("Access-Control-Allow-Origin", "*")
        if download:
            self.send_header("Content-Disposition",
                             'attachment; filename="large.bin"')
        self.end_headers()
        if self.command == "HEAD":
            return
        pattern = bytes(range(251))
        sent = 0
        while sent < total:
            size = min(chunk, total - sent)
            start = sent % 251
            block = (pattern[start:] + pattern * (size // 251 + 1))[:size]
            try:
                self.wfile.write(block)
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError):
                return  # client went away mid-stream; nothing to fix
            sent += size
            if delay and sent < total:
                time.sleep(delay / 1000.0)

    # -- WebSocket echo (K3): real RFC 6455 over the HTTP connection -----
    def _websocket_echo(self):
        """Upgrade to WebSocket and echo text/binary frames.

        Handles masked client frames, 16/64-bit lengths, fragmentation
        reassembly, ping->pong and the close handshake. Sends a
        ``welcome`` text frame right after the upgrade so clients can
        prove server->client push. No third-party code.
        """
        key = self.headers.get("Sec-WebSocket-Key")
        upgrade = (self.headers.get("Upgrade") or "").lower()
        if not key or upgrade != "websocket":
            return self._json(400, {
                "error": "websocket upgrade required",
                "hint": "connect with ws://.../ws/echo"})
        accept = base64.b64encode(hashlib.sha1(
            (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()
        ).digest()).decode()
        self.send_response(101, "Switching Protocols")
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        self.end_headers()
        self.close_connection = True
        try:
            self._ws_send(0x1, b"welcome")
            fragments = bytearray()
            fragment_opcode = None
            while True:
                frame = self._ws_recv()
                if frame is None:
                    return
                fin, opcode, payload = frame
                if opcode == 0x8:  # close: echo code/reason, then end
                    self._ws_send(0x8, payload[:125])
                    return
                if opcode == 0x9:  # ping -> pong, same payload
                    self._ws_send(0xA, payload)
                    continue
                if opcode == 0xA:  # pong: ignore
                    continue
                if opcode in (0x1, 0x2):
                    fragment_opcode = opcode
                    fragments = bytearray(payload)
                elif opcode == 0x0 and fragment_opcode is not None:
                    fragments.extend(payload)
                else:
                    continue
                if fin and fragment_opcode is not None:
                    self._ws_send(fragment_opcode, bytes(fragments))
                    fragments = bytearray()
                    fragment_opcode = None
        except (BrokenPipeError, ConnectionResetError, OSError):
            return

    def _ws_recv(self):
        """Read one frame; returns (fin, opcode, payload) or None."""
        head = self.rfile.read(2)
        if len(head) < 2:
            return None
        fin = bool(head[0] & 0x80)
        opcode = head[0] & 0x0F
        masked = bool(head[1] & 0x80)
        length = head[1] & 0x7F
        if length == 126:
            length = struct.unpack(">H", self.rfile.read(2))[0]
        elif length == 127:
            length = struct.unpack(">Q", self.rfile.read(8))[0]
        mask = self.rfile.read(4) if masked else b""
        payload = bytearray()
        while len(payload) < length:
            piece = self.rfile.read(min(65536, length - len(payload)))
            if not piece:
                return None
            payload.extend(piece)
        if masked:
            payload = bytearray(
                b ^ mask[i % 4] for i, b in enumerate(payload))
        return fin, opcode, bytes(payload)

    def _ws_send(self, opcode: int, payload: bytes):
        head = bytearray([0x80 | opcode])
        length = len(payload)
        if length < 126:
            head.append(length)
        elif length < 65536:
            head.append(126)
            head.extend(struct.pack(">H", length))
        else:
            head.append(127)
            head.extend(struct.pack(">Q", length))
        self.wfile.write(bytes(head) + payload)
        self.wfile.flush()

    def _upload_echo(self):
        """Crude multipart/form-data echo: filename + text content of
        every file part, so upload tests can assert the real bytes the
        browser sent. Not a general multipart parser."""
        body = self._read_body()
        content_type = self.headers.get("Content-Type") or ""
        boundary = None
        for part in content_type.split(";"):
            part = part.strip()
            if part.startswith("boundary="):
                boundary = part[len("boundary="):].strip('"')
        files = []
        if boundary:
            delimiter = ("--" + boundary).encode()
            for chunk in body.split(delimiter):
                if b"filename=" not in chunk:
                    continue
                head, _, payload = chunk.partition(b"\r\n\r\n")
                if not _:
                    head, _, payload = chunk.partition(b"\n\n")
                match = re.search(
                    r'filename="([^"]*)"',
                    head.decode("utf-8", "replace"))
                filename = match.group(1) if match else ""
                if payload.endswith(b"\r\n"):
                    payload = payload[:-2]
                files.append({
                    "filename": filename,
                    "size": len(payload),
                    "content": payload.decode("utf-8", "replace"),
                })
        if "application/json" in (self.headers.get("Accept") or ""):
            return self._json(200, {"files": files})
        items = "".join(
            f'<div class="uploaded-file">{html.escape(f["filename"])}:'
            f'{f["size"]}:{html.escape(f["content"])}</div>'
            for f in files)
        return self._send(200, _page(
            "Upload Result",
            f'<h1 id="upload-result-heading">Upload Result</h1>'
            f'<div id="upload-result">{items or "no files"}</div>'))

    def _login_post(self):
        form = {k: v[0] for k, v in
                parse_qs(self._read_body().decode("utf-8", "replace")).items()}
        if form.get("username") == DEMO_USER and \
                form.get("password") == DEMO_PASSWORD:
            token = secrets.token_hex(16)
            SESSIONS[token] = DEMO_USER
            return self._redirect("/protected", extra_headers=[
                ("Set-Cookie",
                 f"{SESSION_COOKIE}={token}; Path=/; HttpOnly")])
        return self._send(401, LOGIN_HTML.format(
            error='<p id="login-error">Invalid credentials</p>').encode())


class _NoDelayHTTPServer(ThreadingHTTPServer):
    """ThreadingHTTPServer with TCP_NODELAY on accepted sockets.

    Without it, Nagle + delayed ACK adds ~40ms to every reused
    connection (headers and body are separate writes), which polluted
    driver goto benchmarks in round 4. Real servers set NODELAY.
    """

    def get_request(self):
        request, client_address = super().get_request()
        request.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return request, client_address


def make_server(host: str = "127.0.0.1", port: int = 8931,
                verbose: bool = False) -> ThreadingHTTPServer:
    server = _NoDelayHTTPServer((host, port), Handler)
    server.daemon_threads = True
    server.verbose = verbose  # type: ignore[attr-defined]
    return server


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="RAPIDON local test server")
    parser.add_argument("--host", default=os.environ.get(
        "RAPIDON_TESTSERVER_HOST", "127.0.0.1"))
    parser.add_argument("--port", type=int, default=int(os.environ.get(
        "RAPIDON_TESTSERVER_PORT", "8931")))
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args(argv)
    server = make_server(args.host, args.port, args.verbose)
    host, port = server.server_address[:2]
    print(f"rapidon-testserver listening on http://{host}:{port} "
          f"(demo login: {DEMO_USER}/{DEMO_PASSWORD})", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
