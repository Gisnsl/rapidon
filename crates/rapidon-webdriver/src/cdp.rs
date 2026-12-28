//! RAPIDON's own CDP endpoint (round 5f, H1): Chrome DevTools
//! Protocol over the *same* core/session as WebDriver. A CDP
//! WebSocket bound to `/session/{id}/cdp` routes every method
//! through that session's thread and page, so navigation,
//! cookies, storage and dialogs are shared with the WebDriver
//! commands on the same session — not a second browser.
//! `/cdp` is the browser-level endpoint: Target.createTarget
//! creates a real WebDriver session and attaches to it.
//!
//! Honest scope: the domains/methods in `dispatch` below are
//! implemented and tested (docs/round5-f.md matrix); anything
//! else returns CDP error -32601 (method not found), never a
//! fake success. Page.javascriptDialogOpening/Closed events
//! are emitted from the shared modal-dialog handle.

use std::io::Read;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use rapidon_engine::{Cookie, FindScope, PrintOptions, WaitStrategy};
use serde_json::{json, Value};

use crate::{Op, Server, Session, VERSION};

fn ok(result: Value) -> Value {
    json!({"result": result})
}
fn err(code: i64, message: impl Into<String>) -> Value {
    json!({"error": {"code": code, "message": message.into()}})
}
fn invalid(message: impl Into<String>) -> Value {
    err(-32602, message)
}

/// Envelope with protocol events the connection layer must emit
/// after the response (round 5h: execution contexts). The
/// `_rapidonEvents` key is stripped before the client sees it.
fn ok_events(result: Value, events: Vec<Value>) -> Value {
    json!({"result": result, "_rapidonEvents": events})
}

/// Allocate a fresh execution context id and build its
/// Runtime.executionContextCreated event. `world` is the isolated
/// world name (Playwright utility world); None is the main world.
/// The engine is single-realm (declared): contexts are distinct
/// protocol identities over the same page realm, which is what
/// CDP clients key their world bookkeeping on.
fn context_event(
    session: &mut Session,
    frame_id: &str,
    origin: &str,
    world: Option<&str>,
) -> (u64, Value) {
    session.cdp_context_seq += 1;
    let id = session.cdp_context_seq;
    let event = json!({
        "method": "Runtime.executionContextCreated",
        "params": {"context": {
            "id": id,
            "origin": origin,
            "name": world.unwrap_or(""),
            "uniqueId": format!("rapidon-context-{id}"),
            "auxData": {
                "isDefault": world.is_none(),
                "type": if world.is_none() { "default" } else { "isolated" },
                "frameId": frame_id,
            },
        }},
    });
    (id, event)
}

fn current_frame_id(session: &Session) -> String {
    session
        .current
        .and_then(|i| session.windows.get(i))
        .map(|w| w.handle.clone())
        .unwrap_or_default()
}

/// Fresh main + isolated-world context events for a navigation.
fn navigation_context_events(session: &mut Session, url: &str) -> Vec<Value> {
    let frame_id = current_frame_id(session);
    let origin = crate::origin_of(url);
    let mut events = vec![json!({
        "method": "Runtime.executionContextsCleared", "params": {},
    })];
    let (_, main) = context_event(session, &frame_id, &origin, None);
    events.push(main);
    for world in session.cdp_worlds.clone() {
        let (_, event) =
            context_event(session, &frame_id, &origin, Some(&world));
        events.push(event);
    }
    events
}

/// Convert an engine result value to a CDP RemoteObject. Element
/// markers become node handles; objects/arrays become held
/// objectIds when returnByValue is false (Playwright/Puppeteer
/// evaluateHandle), primitives always carry their value.
/// JS that stores a non-primitive result in the page realm and
/// returns a marker, so object identity/functions survive the
/// engine's JSON result conversion (Playwright's utility script
/// object is the canonical case, round 5h).
const CDP_STORE_RESULT_JS: &str = "function __rapidonCdpStore(__v) { \
  if (__v === null || (typeof __v !== 'object' && typeof __v !== 'function')) \
    return __v; \
  globalThis.__rapidonCdpObjects = globalThis.__rapidonCdpObjects || {}; \
  globalThis.__rapidonCdpSeq = (globalThis.__rapidonCdpSeq || 0) + 1; \
  var __id = 'rapidon-cdp-obj-' + globalThis.__rapidonCdpSeq; \
  globalThis.__rapidonCdpObjects[__id] = __v; \
  return {__rapidonCdpObject: __id, \
    __rapidonType: typeof __v, \
    __rapidonSubtype: Array.isArray(__v) ? 'array' \
      : (__v && (__v.nodeType === 1 || __v.nodeType === 9) \
        ? 'node' : null), \
    __rapidonClass: (__v && __v.constructor && __v.constructor.name) || 'Object', \
    __rapidonDescription: __v && __v.nodeType === 9 \
      ? '#document' \
      : (__v && __v.nodeType === 1 \
        ? String(__v.nodeName || '').toLowerCase() \
        : String(__v))}; } \
function __rapidonCdpUnwrap(__v) { \
  if (__v && __v.__rapidonUndefined) return undefined; \
  if (__v && __v.__rapidonUnserializable) { \
    var __u = __v.__rapidonUnserializable; \
    if (__u === 'Infinity') return Infinity; \
    if (__u === '-Infinity') return -Infinity; \
    if (__u === 'NaN') return NaN; \
    if (__u === '-0') return -0; \
    if (__u.slice(-1) === 'n') { \
      try { return BigInt(__u.slice(0, -1)); } catch (e) {} } \
    return undefined; } \
  return __v && __v.__rapidonCdpObject && globalThis.__rapidonCdpObjects \
    ? globalThis.__rapidonCdpObjects[__v.__rapidonCdpObject] : __v; }";

async fn remote_object(
    session: &mut Session,
    value: Value,
    return_by_value: bool,
) -> Value {
    if let Some(object_id) = value
        .get("__rapidonCdpObject")
        .and_then(|v| v.as_str())
        .map(|v| v.to_string())
    {
        let kind = value
            .get("__rapidonType")
            .and_then(|v| v.as_str())
            .unwrap_or("object")
            .to_string();
        let subtype = value
            .get("__rapidonSubtype")
            .and_then(|v| v.as_str())
            .map(|v| v.to_string());
        let class_name = value
            .get("__rapidonClass")
            .and_then(|v| v.as_str())
            .unwrap_or("Object")
            .to_string();
        let description = value
            .get("__rapidonDescription")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        session.cdp_objects.insert(object_id.clone(), value);
        let mut remote = json!({
            "type": kind, "className": class_name,
            "description": description, "objectId": object_id,
        });
        if let Some(subtype) = subtype {
            remote["subtype"] = json!(subtype);
        }
        return remote;
    }
    if let Some(element_id) = value
        .get(crate::ELEMENT_KEY)
        .and_then(|v| v.as_str())
        .map(|v| v.to_string())
    {
        if return_by_value {
            return json!({"type": "object", "subtype": "node",
                          "value": value});
        }
        let object_id = format!("rapidon-el-{element_id}");
        session.cdp_objects.insert(object_id.clone(), value);
        let node_name = session
            .page_mut()
            .execute_sync(
                "return arguments[0] ? arguments[0].nodeName : '';",
                &json!([{crate::ELEMENT_KEY: element_id}]),
            )
            .await
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_default();
        return json!({
            "type": "object", "subtype": "node",
            "className": format!("HTML{}Element", node_name.to_lowercase()
                .chars().next().map(|c| c.to_uppercase().collect::<String>())
                .unwrap_or_default()),
            "description": node_name.to_lowercase(),
            "objectId": object_id,
        });
    }
    let (kind, subtype) = match &value {
        Value::Null => ("object", Some("null")),
        Value::Bool(_) => ("boolean", None),
        Value::Number(_) => ("number", None),
        Value::String(_) => ("string", None),
        Value::Array(_) => ("object", Some("array")),
        Value::Object(_) => ("object", None),
    };
    if !return_by_value
        && matches!(value, Value::Array(_) | Value::Object(_))
    {
        session.cdp_next_object += 1;
        let object_id = format!("rapidon-obj-{}", session.cdp_next_object);
        let description = if matches!(value, Value::Array(_)) {
            "Array".to_string()
        } else {
            "Object".to_string()
        };
        session.cdp_objects.insert(object_id.clone(), value);
        let mut remote = json!({
            "type": "object", "className": description,
            "description": description, "objectId": object_id,
        });
        if let Some(subtype) = subtype {
            remote["subtype"] = json!(subtype);
        }
        return remote;
    }
    let mut remote = json!({"type": kind, "value": value});
    if let Some(subtype) = subtype {
        remote["subtype"] = json!(subtype);
    }
    remote
}

fn target_info(session: &mut Session, index: usize) -> Value {
    let window = &mut session.windows[index];
    json!({
        "targetId": window.handle,
        "type": "page",
        "title": window.page.title(),
        "url": window.page.url(),
        "attached": true,
        "canAccessOpener": true,
    })
}

/// Tab target for the same window (round 5m): modern CDP
/// clients (Puppeteer 26) auto-attach tab targets at browser
/// level with page targets excluded, then auto-attach the page
/// child from the tab session. One RAPIDON window is exactly
/// one tab with one page, so both targets are real identities
/// over the same window; the tab id is `tab-<page handle>`.
fn tab_target_info(session: &mut Session, index: usize) -> Value {
    let active = session.current == Some(index);
    let window = &mut session.windows[index];
    json!({
        "targetId": format!("tab-{}", window.handle),
        "type": "tab",
        "title": window.page.title(),
        "url": window.page.url(),
        "attached": true,
        "canAccessOpener": true,
        "embedderData": {
            "tabStripIndex": index,
            "tabActive": active,
            "tabPinned": false,
        },
    })
}

/// Page handle behind a page or tab target id.
fn page_handle_of(target_id: &str) -> &str {
    target_id.strip_prefix("tab-").unwrap_or(target_id)
}

fn cookie_cdp(cookie: &Cookie) -> Value {
    json!({
        "name": cookie.name,
        "value": cookie.value,
        "domain": cookie.domain,
        "path": cookie.path,
        "expires": cookie.expiry.map(|e| e as f64).unwrap_or(-1.0),
        "size": cookie.name.len() + cookie.value.len(),
        "httpOnly": cookie.http_only,
        "secure": cookie.secure,
        "session": cookie.expiry.is_none(),
        "sameSite": cookie.same_site.clone().unwrap_or_else(|| "Lax".into()),
        "priority": "Medium",
        "sourceScheme": if cookie.secure { "Secure" } else { "NonSecure" },
    })
}

fn parse_cookie(params: &Value) -> Result<Cookie, Value> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("cookie name required"))?;
    let value = params
        .get("value")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let domain = params
        .get("domain")
        .and_then(|v| v.as_str())
        .map(|d| d.trim_start_matches('.').to_string())
        .unwrap_or_default();
    Ok(Cookie {
        name: name.to_string(),
        value: value.to_string(),
        domain,
        path: params
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("/")
            .to_string(),
        secure: params.get("secure").and_then(|v| v.as_bool()).unwrap_or(false),
        http_only: params
            .get("httpOnly")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        expiry: params
            .get("expires")
            .and_then(|v| v.as_f64())
            .filter(|e| *e > 0.0)
            .map(|e| e as i64),
        same_site: params
            .get("sameSite")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        partitioned: params
            .get("partitionKey")
            .map(|v| !v.is_null())
            .unwrap_or(false),
    })
}

async fn evaluate(session: &mut Session, params: &Value) -> Value {
    let expression = match params.get("expression").and_then(|v| v.as_str()) {
        Some(e) => e.to_string(),
        None => return invalid("Runtime.evaluate requires expression"),
    };
    let await_promise = params
        .get("awaitPromise")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let return_by_value_early = params
        .get("returnByValue")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let result = if await_promise {
        // execute_async passes a callback as last argument.
        let store = if return_by_value_early {
            "function(v) { __cb(v); }"
        } else {
            "function(v) { __cb(__rapidonCdpStore(v)); }"
        };
        let script = format!(
            "{CDP_STORE_RESULT_JS} \
             var __cb = arguments[arguments.length - 1]; \
             Promise.resolve().then(function() {{ return ({expression}); }})\
               .then({store}, \
                     function(e) {{ __cb({{__cdpError: String(e && e.message || e)}}); }});"
        );
        session
            .page_mut()
            .execute_async(&script, &json!([]), Duration::from_secs(30))
            .await
    } else if !return_by_value_early {
        let trimmed = expression.trim().trim_end_matches(';');
        let wrapped = format!(
            "{CDP_STORE_RESULT_JS} return __rapidonCdpStore(({trimmed}));"
        );
        match session.page_mut().execute_sync(&wrapped, &json!([])).await {
            Ok(v) => Ok(v),
            Err(_) => {
                session
                    .page_mut()
                    .execute_sync(&expression, &json!([]))
                    .await
            }
        }
    } else {
        // Expression first; fall back to statement form.
        let wrapped = format!("return ({expression});");
        match session.page_mut().execute_sync(&wrapped, &json!([])).await {
            Ok(v) => Ok(v),
            Err(_) => {
                session
                    .page_mut()
                    .execute_sync(&expression, &json!([]))
                    .await
            }
        }
    };
    match result {
        Ok(value) => {
            if let Some(message) = value
                .get("__cdpError")
                .and_then(|v| v.as_str())
            {
                return ok(json!({
                    "result": {"type": "object", "subtype": "error",
                               "description": message},
                    "exceptionDetails": {
                        "exceptionId": 1, "text": "Uncaught",
                        "lineNumber": 0, "columnNumber": 0,
                        "exception": {"type": "object", "subtype": "error",
                                      "description": message},
                    },
                }));
            }
            let return_by_value = params
                .get("returnByValue")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let remote = remote_object(session, value, return_by_value).await;
            ok(json!({"result": remote}))
        }
        Err(e) => ok(json!({
            "result": {"type": "object", "subtype": "error",
                       "description": e.to_string()},
            "exceptionDetails": {
                "exceptionId": 1, "text": "Uncaught",
                "lineNumber": 0, "columnNumber": 0,
                "exception": {"type": "object", "subtype": "error",
                              "description": e.to_string()},
            },
        })),
    }
}

/// Real status/headers/mime of the last document response in
/// capture, for the Network.responseReceived event the
/// connection layer emits after Page.navigate (round 5m:
/// previously a hardcoded 200). Internal `_rapidon*` result
/// keys carry it; they are stripped before the client reply.
fn last_document_response(session: &mut Session) -> Value {
    let responses = session.page_mut().capture().responses_json();
    let Some(entries) = responses.as_array() else {
        return json!({});
    };
    let entry = entries
        .iter()
        .rev()
        .find(|e| e["resourceType"].as_str() == Some("Document"))
        .or_else(|| entries.last());
    match entry {
        Some(entry) => json!({
            "_rapidonStatus": entry["status"].clone(),
            "_rapidonHeaders": entry["headers"].clone(),
            "_rapidonMimeType": entry["mimeType"].clone(),
            "_rapidonFinalUrl": entry["url"].clone(),
        }),
        None => json!({}),
    }
}

/// Dispatch one CDP method on the session thread. Returns the
/// `{result}` / `{error}` envelope (without id/sessionId).
pub(crate) async fn dispatch(
    session: &mut Session,
    method: &str,
    params: &Value,
) -> Value {
    match method {
        // -- Browser -------------------------------------------------
        "Browser.getVersion" => ok(json!({
            "protocolVersion": "1.3",
            "product": format!("rapidon/{VERSION}"),
            "revision": "rapidon",
            "userAgent": session.browser.user_agent(),
            "jsVersion": "obscura",
        })),
        "Browser.setDownloadBehavior" => {
            // Real: deny/allow + download directory on the session
            // (round 5k; was a silent no-op).
            match params.get("behavior").and_then(|v| v.as_str()) {
                Some("deny") => session.downloads_denied = true,
                Some("allow") | Some("allowAndName") | Some("default") => {
                    session.downloads_denied = false;
                }
                Some(other) => {
                    return invalid(format!("download behavior {other:?}"))
                }
                None => {}
            }
            if let Some(path) =
                params.get("downloadPath").and_then(|v| v.as_str())
            {
                if !path.is_empty() {
                    session.download_dir = std::path::PathBuf::from(path);
                    session.download_dir_owned = false;
                }
            }
            ok(json!({}))
        }
        "Browser.getWindowForTarget" => ok(json!({
            "windowId": 1,
            "bounds": {"left": 0, "top": 0,
                       "width": session.screen.0 as i64,
                       "height": session.screen.1 as i64,
                       "windowState": "normal"},
        })),
        // -- Target --------------------------------------------------
        "Target.getTargets" => {
            let targets: Vec<Value> = (0..session.windows.len())
                .map(|i| target_info(session, i))
                .collect();
            ok(json!({"targetInfos": targets}))
        }
        "Target.getTargetInfo" => {
            // By id when given (page or tab target), else the
            // current window (round 5m).
            let wanted = params
                .get("targetId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if wanted == "rapidon-browser" {
                return ok(json!({"targetInfo": {
                    "targetId": "rapidon-browser",
                    "type": "browser",
                    "title": "rapidon",
                    "url": "",
                    "attached": true,
                    "canAccessOpener": false,
                }}));
            }
            let index = if wanted.is_empty() {
                session.current.unwrap_or(0)
            } else {
                match session
                    .windows
                    .iter()
                    .position(|w| w.handle == page_handle_of(wanted))
                {
                    Some(index) => index,
                    None => {
                        return err(
                            -32000,
                            format!("no target {wanted:?}"),
                        )
                    }
                }
            };
            if session.windows.is_empty() || index >= session.windows.len() {
                return err(-32000, "no target");
            }
            if wanted.starts_with("tab-") {
                ok(json!({"targetInfo": tab_target_info(session, index)}))
            } else {
                ok(json!({"targetInfo": target_info(session, index)}))
            }
        }
        "Target.getBrowserContexts" => {
            // The connection layer intercepts this and answers
            // from the server registry; dispatch alone (one
            // session thread) can only see its own context.
            ok(json!({"browserContextIds": []}))
        }
        // Served by the connection layer (round 5m): creating
        // or disposing a context spawns/deletes a whole
        // session, which one session thread cannot do. These
        // arms are only reached if dispatch is called without
        // the connection layer in front of it.
        "Target.createBrowserContext"
        | "Target.disposeBrowserContext" => err(
            -32000,
            "browser contexts are served by the CDP connection \
             layer, not a page session",
        ),
        "Target.attachToTarget" => {
            let target_id = params
                .get("targetId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match session
                .windows
                .iter()
                .position(|w| w.handle == page_handle_of(target_id))
            {
                Some(index) => {
                    session.current = Some(index);
                    ok(json!({"sessionId": target_id}))
                }
                None => err(-32000, format!("no target {target_id:?}")),
            }
        }
        "Target.activateTarget" => {
            let target_id = params
                .get("targetId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match session
                .windows
                .iter()
                .position(|w| w.handle == page_handle_of(target_id))
            {
                Some(index) => {
                    session.current = Some(index);
                    ok(json!({}))
                }
                None => err(-32000, format!("no target {target_id:?}")),
            }
        }
        // Protocol bookkeeping only: discovery/auto-attach events
        // are emitted by the connection layer on createTarget;
        // detach leaves the WebDriver session alive by design.
        "Target.detachFromTarget" | "Target.setDiscoverTargets"
        | "Target.setAutoAttach" => ok(json!({})),
        "Target.createTarget" => {
            let url = params
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("about:blank")
                .to_string();
            match session.open_window(&url).await {
                Ok(handle) => {
                    // The new page is the session's current
                    // window, like a freshly opened tab.
                    if let Some(index) = session
                        .windows
                        .iter()
                        .position(|w| w.handle == handle)
                    {
                        session.current = Some(index);
                    }
                    ok(json!({"targetId": handle}))
                }
                Err(e) => err(-32000, e.message),
            }
        }
        "Target.closeTarget" => {
            let target_id = params
                .get("targetId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match session
                .windows
                .iter()
                .position(|w| w.handle == page_handle_of(target_id))
            {
                Some(index) => {
                    session.windows.remove(index);
                    session.current = match session.current {
                        Some(current) if current == index => {
                            if session.windows.is_empty() {
                                None
                            } else {
                                Some(0)
                            }
                        }
                        Some(current) if current > index => {
                            Some(current - 1)
                        }
                        other => other,
                    };
                    ok(json!({"success": true}))
                }
                None => ok(json!({"success": false})),
            }
        }
        // -- Page ----------------------------------------------------
        "Page.enable" | "Page.disable"
        | "Page.setLifecycleEventsEnabled" => {
            // Lifecycle events are emitted after navigations
            // regardless (see serve loop); enable/disable is
            // protocol bookkeeping over that real surface.
            ok(json!({}))
        }
        "Page.bringToFront" => {
            // Single visible window per session: the current
            // window is by construction the front one; activating
            // it is the real state change available.
            ok(json!({}))
        }
        "Page.stopLoading" => {
            // Driver commands are synchronous: when this runs,
            // no load is in flight on the session thread, so
            // stopping is genuinely complete.
            ok(json!({}))
        }
        "Page.setInterceptFileChooserDialog" => {
            let enabled = params
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if enabled {
                err(
                    -32000,
                    "file chooser interception needs a                      Page.fileChooserOpened surface RAPIDON does                      not have; use WebDriver sendKeys on the file                      input",
                )
            } else {
                ok(json!({}))
            }
        }
        "Page.navigate" => {
            let url = match params.get("url").and_then(|v| v.as_str()) {
                Some(u) => u.to_string(),
                None => return invalid("Page.navigate requires url"),
            };
            let frame_id = session
                .current
                .and_then(|i| session.windows.get(i))
                .map(|w| w.handle.clone())
                .unwrap_or_default();
            match session
                .page_mut()
                .goto(&url, Some(Duration::from_secs(60)), WaitStrategy::Load)
                .await
            {
                Ok(()) => {
                    let final_url = session.page_mut().url();
                    let title = session.page_mut().title();
                    let mut result = json!({
                        "frameId": frame_id,
                        "loaderId": format!("{frame_id}-loader-{}", crate::now_unix_ms()),
                        "_rapidonFinalUrl": final_url,
                        "_rapidonTitle": title,
                    });
                    if let (Some(result_map), Some(extra_map)) = (
                        result.as_object_mut(),
                        last_document_response(session).as_object(),
                    ) {
                        for (key, value) in extra_map {
                            result_map
                                .entry(key.clone())
                                .or_insert_with(|| value.clone());
                        }
                    }
                    let events =
                        navigation_context_events(session, &final_url);
                    ok_events(result, events)
                }
                Err(e) => ok(json!({
                    "frameId": frame_id,
                    "errorText": e.to_string(),
                })),
            }
        }
        "Page.reload" => match session.page_mut().refresh().await {
            Ok(()) => {
                let url = session.page_mut().url();
                let title = session.page_mut().title();
                let frame_id = current_frame_id(session);
                let mut result = json!({
                    "frameId": frame_id,
                    "loaderId": format!(
                        "{frame_id}-loader-{}",
                        crate::now_unix_ms()
                    ),
                    "_rapidonFinalUrl": url,
                    "_rapidonTitle": title,
                });
                if let (Some(result_map), Some(extra_map)) = (
                    result.as_object_mut(),
                    last_document_response(session).as_object(),
                ) {
                    for (key, value) in extra_map {
                        result_map
                            .entry(key.clone())
                            .or_insert_with(|| value.clone());
                    }
                }
                let events = navigation_context_events(session, &url);
                ok_events(result, events)
            }
            Err(e) => err(-32000, e.to_string()),
        },
        "Page.getFrameTree" => {
            let index = session.current.unwrap_or(0);
            if session.windows.is_empty() {
                return err(-32000, "no page");
            }
            let window = &mut session.windows[index];
            ok(json!({"frameTree": {"frame": {
                "id": window.handle,
                "loaderId": window.handle,
                "url": window.page.url(),
                "domainAndRegistry": "",
                "securityOrigin": crate::origin_of(&window.page.url()),
                "mimeType": "text/html",
                "secureContextType": "Secure",
                "crossOriginIsolatedContextType": "NotIsolated",
                "gatedAPIFeatures": [],
            }}}))
        }
        "Page.getLayoutMetrics" => {
            let (w, h) = session.page_mut().viewport();
            ok(json!({
                "layoutViewport": {"pageX": 0, "pageY": 0,
                    "clientWidth": w, "clientHeight": h},
                "visualViewport": {"offsetX": 0, "offsetY": 0,
                    "pageX": 0, "pageY": 0, "clientWidth": w,
                    "clientHeight": h, "scale": 1, "zoom": 1},
                "contentSize": {"x": 0, "y": 0, "width": w, "height": h},
                "cssLayoutViewport": {"pageX": 0, "pageY": 0,
                    "clientWidth": w, "clientHeight": h},
                "cssVisualViewport": {"offsetX": 0, "offsetY": 0,
                    "pageX": 0, "pageY": 0, "clientWidth": w,
                    "clientHeight": h, "scale": 1, "zoom": 1},
                "cssContentSize": {"x": 0, "y": 0, "width": w, "height": h},
            }))
        }
        "Page.captureScreenshot" => {
            match session.page_mut().screenshot_png().await {
                Ok(png) => ok(json!({
                    "data": base64::engine::general_purpose::STANDARD.encode(png)
                })),
                Err(e) => err(-32000, e.to_string()),
            }
        }
        "Page.printToPDF" => {
            let mut options = PrintOptions::default();
            options.landscape =
                params.get("landscape").and_then(|v| v.as_bool()).unwrap_or(false);
            options.background = params
                .get("printBackground")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Some(scale) = params.get("scale").and_then(|v| v.as_f64()) {
                options.scale = scale as f32;
            }
            if let Some(w) = params.get("paperWidth").and_then(|v| v.as_f64()) {
                options.page_width_cm = (w * 2.54) as f32;
            }
            if let Some(h) = params.get("paperHeight").and_then(|v| v.as_f64()) {
                options.page_height_cm = (h * 2.54) as f32;
            }
            for (key, slot) in [
                ("marginTop", &mut options.margin_top_cm),
                ("marginBottom", &mut options.margin_bottom_cm),
                ("marginLeft", &mut options.margin_left_cm),
                ("marginRight", &mut options.margin_right_cm),
            ] {
                if let Some(v) = params.get(key).and_then(|v| v.as_f64()) {
                    *slot = (v * 2.54) as f32;
                }
            }
            options.display_header_footer = params
                .get("displayHeaderFooter")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let template = |key: &str| -> Option<String> {
                params
                    .get(key)
                    .and_then(|v| v.as_str())
                    .filter(|t| !t.is_empty())
                    .map(|t| {
                        let mut text = t.to_string();
                        for class in
                            ["pageNumber", "totalPages", "date", "title", "url"]
                        {
                            text = text.replace(
                                &format!("<span class=\"{class}\"></span>"),
                                &format!("{{{class}}}"),
                            );
                        }
                        text
                    })
            };
            options.header_template = template("headerTemplate");
            options.footer_template = template("footerTemplate");
            if options.header_template.is_some()
                || options.footer_template.is_some()
            {
                options.display_header_footer = true;
            }
            match session.page_mut().print_pdf(&options).await {
                Ok(pdf) => {
                    if params.get("transferMode").and_then(|v| v.as_str())
                        == Some("ReturnAsStream")
                    {
                        let handle = format!(
                            "rapidon-stream-{}",
                            session.cdp_next_stream
                        );
                        session.cdp_next_stream += 1;
                        session.cdp_streams.insert(handle.clone(), pdf);
                        ok(json!({"stream": handle}))
                    } else {
                        ok(json!({
                            "data": base64::engine::general_purpose::STANDARD
                                .encode(pdf)
                        }))
                    }
                }
                Err(e) => err(-32000, e.to_string()),
            }
        }
        "Page.handleJavaScriptDialog" => {
            let accept = params
                .get("accept")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let dialogs = session.browser.dialog_handle();
            if let Some(text) = params.get("promptText").and_then(|v| v.as_str()) {
                let _ = dialogs.send_text(text);
            }
            let result = if accept {
                dialogs.accept()
            } else {
                dialogs.dismiss()
            };
            match result {
                Ok(()) => {
                    session.shared.record_prompt_closed(accept);
                    ok(json!({}))
                }
                Err(e) => err(-32000, e.to_string()),
            }
        }
        "Page.addScriptToEvaluateOnNewDocument" => {
            let source = params
                .get("source")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(world) =
                params.get("worldName").and_then(|v| v.as_str())
            {
                if !session.cdp_worlds.iter().any(|w| w == world) {
                    session.cdp_worlds.push(world.to_string());
                }
            }
            let id = format!("cdp-preload-{}", session.preload_scripts.len() + 1);
            session.preload_scripts.push(crate::PreloadScript {
                id: id.clone(),
                declaration: source,
                args: json!([]),
                contexts: Vec::new(),
            });
            ok(json!({"identifier": id}))
        }
        "Page.removeScriptToEvaluateOnNewDocument" => {
            let id = params
                .get("identifier")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            session.preload_scripts.retain(|s| s.id != id);
            ok(json!({}))
        }
        "Page.createIsolatedWorld" => {
            // Single-realm engine (declared), but the protocol
            // identity must be real: a distinct context id plus
            // Runtime.executionContextCreated naming the world,
            // or Playwright's utility-world promise never
            // resolves and every evaluate hangs (round 5h).
            let world = params
                .get("worldName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !world.is_empty()
                && !session.cdp_worlds.iter().any(|w| w == &world)
            {
                session.cdp_worlds.push(world.clone());
            }
            let frame_id = params
                .get("frameId")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| current_frame_id(session));
            let origin = crate::origin_of(&session.page_mut().url());
            let (id, event) = context_event(
                session,
                &frame_id,
                &origin,
                if world.is_empty() { None } else { Some(&world) },
            );
            ok_events(json!({"executionContextId": id}), vec![event])
        }
        "Page.getNavigationHistory" => {
            let url = session.page_mut().url();
            let title = session.page_mut().title();
            ok(json!({
                "currentIndex": 0,
                "entries": [{"id": 0, "url": url, "userTypedURL": url,
                             "title": title, "transitionType": "typed"}],
            }))
        }
        // -- Runtime -------------------------------------------------
        "Runtime.enable" => {
            let frame_id = current_frame_id(session);
            let origin = crate::origin_of(&session.page_mut().url());
            let mut events = Vec::new();
            let (_, main) = context_event(session, &frame_id, &origin, None);
            events.push(main);
            for world in session.cdp_worlds.clone() {
                let (_, event) =
                    context_event(session, &frame_id, &origin, Some(&world));
                events.push(event);
            }
            ok_events(json!({}), events)
        }
        "Runtime.disable"
        | "Runtime.runIfWaitingForDebugger"
        | "Runtime.setAsyncCallStackDepth"
        | "Runtime.setCustomObjectFormatterEnabled" => ok(json!({})),
        "Runtime.evaluate" => evaluate(session, params).await,
        "Runtime.callFunctionOn" => {
            let declaration = match params
                .get("functionDeclaration")
                .and_then(|v| v.as_str())
            {
                Some(d) => d.to_string(),
                None => return invalid("functionDeclaration required"),
            };
            let this_value = match params.get("objectId").and_then(|v| v.as_str()) {
                Some(object_id) => match session.cdp_objects.get(object_id) {
                    Some(value) => value.clone(),
                    None => return err(-32000, format!("no object {object_id:?}")),
                },
                None => Value::Null,
            };
            let mut args: Vec<Value> = vec![this_value];
            if let Some(items) = params.get("arguments").and_then(|v| v.as_array()) {
                for item in items {
                    if let Some(object_id) =
                        item.get("objectId").and_then(|v| v.as_str())
                    {
                        match session.cdp_objects.get(object_id) {
                            Some(value) => args.push(value.clone()),
                            None => {
                                return err(
                                    -32000,
                                    format!("no object {object_id:?}"),
                                )
                            }
                        }
                    } else if let Some(unserializable) = item
                        .get("unserializableValue")
                        .and_then(|v| v.as_str())
                    {
                        args.push(json!({
                            "__rapidonUnserializable": unserializable,
                        }));
                    } else if let Some(value) = item.get("value") {
                        args.push(value.clone());
                    } else {
                        // {value: undefined} serializes to {}
                        // (round 5m): it must stay undefined in
                        // the page, not become null —
                        // Puppeteer's waitForSelector passes
                        // visible=undefined and checkVisibility
                        // treats null as a real expectation.
                        args.push(json!({"__rapidonUndefined": true}));
                    }
                }
            }
            let await_promise = params
                .get("awaitPromise")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let return_by_value = params
                .get("returnByValue")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let result = if await_promise {
                let store = if return_by_value {
                    "function(v) { __cb(v); }"
                } else {
                    "function(v) { __cb(__rapidonCdpStore(v)); }"
                };
                let script = format!(
                    "{CDP_STORE_RESULT_JS} \
                     var __cb = arguments[arguments.length - 1]; \
                     var __args = Array.prototype.slice.call(arguments, 0, -1) \
                       .map(__rapidonCdpUnwrap); \
                     Promise.resolve().then(function() {{ \
                       return ({declaration}).apply(__args[0], __args.slice(1)); }})\
                       .then({store}, \
                             function(e) {{ __cb({{__cdpError: String(e && e.message || e)}}); }});"
                );
                session
                    .page_mut()
                    .execute_async(&script, &Value::Array(args), Duration::from_secs(30))
                    .await
            } else if !return_by_value {
                let script = format!(
                    "{CDP_STORE_RESULT_JS} \
                     var __args = Array.prototype.slice.call(arguments) \
                       .map(__rapidonCdpUnwrap); \
                     return __rapidonCdpStore(({declaration}) \
                       .apply(__args[0], __args.slice(1)));"
                );
                session
                    .page_mut()
                    .execute_sync(&script, &Value::Array(args))
                    .await
            } else {
                let script = format!(
                    "{CDP_STORE_RESULT_JS} \
                     var __args = Array.prototype.slice.call(arguments) \
                       .map(__rapidonCdpUnwrap); \
                     return ({declaration}).apply(__args[0], __args.slice(1));"
                );
                session
                    .page_mut()
                    .execute_sync(&script, &Value::Array(args))
                    .await
            };
            match result {
                Ok(value) => {
                    if let Some(message) =
                        value.get("__cdpError").and_then(|v| v.as_str())
                    {
                        return ok(json!({
                            "result": {"type": "object", "subtype": "error",
                                       "description": message},
                            "exceptionDetails": {
                                "exceptionId": 1, "text": "Uncaught",
                                "lineNumber": 0, "columnNumber": 0,
                                "exception": {"type": "object",
                                    "subtype": "error",
                                    "description": message},
                            },
                        }));
                    }
                    let remote = remote_object(session, value, return_by_value).await;
                    ok(json!({"result": remote}))
                }
                Err(e) => ok(json!({
                    "result": {"type": "object", "subtype": "error",
                               "description": e.to_string()},
                    "exceptionDetails": {
                        "exceptionId": 1, "text": "Uncaught",
                        "lineNumber": 0, "columnNumber": 0,
                        "exception": {"type": "object", "subtype": "error",
                                      "description": e.to_string()},
                    },
                })),
            }
        }
        "Runtime.getProperties" => {
            let object_id = params
                .get("objectId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match session.cdp_objects.get(object_id).cloned() {
                Some(value) => {
                    let mut properties = Vec::new();
                    if let Value::Object(map) = &value {
                        if map.get(crate::ELEMENT_KEY).is_none() {
                            for (key, item) in map {
                                properties.push(json!({
                                    "name": key,
                                    "value": {"type": "object", "value": item},
                                    "writable": true,
                                    "configurable": true,
                                    "enumerable": true,
                                    "isOwn": true,
                                }));
                            }
                        }
                    }
                    ok(json!({"result": properties, "internalProperties": []}))
                }
                None => err(-32000, format!("no object {object_id:?}")),
            }
        }
        "Runtime.releaseObject" => {
            if let Some(object_id) = params.get("objectId").and_then(|v| v.as_str()) {
                session.cdp_objects.remove(object_id);
                let id_json = serde_json::to_string(object_id)
                    .unwrap_or_else(|_| "\"\"".to_string());
                let _ = session
                    .page_mut()
                    .execute_sync(
                        &format!(
                            "if (globalThis.__rapidonCdpObjects) \
                               delete globalThis.__rapidonCdpObjects[{id_json}]; \
                             return true;"
                        ),
                        &json!([]),
                    )
                    .await;
            }
            ok(json!({}))
        }
        "Runtime.releaseObjectGroup" => ok(json!({})),
        "Runtime.getIsolateId" => ok(json!({"id": "rapidon-isolate"})),
        // -- DOM -----------------------------------------------------
        "DOM.enable" | "DOM.disable" => ok(json!({})),
        "DOM.getDocument" => {
            let depth = params.get("depth").and_then(|v| v.as_i64()).unwrap_or(1);
            let script = format!(
                "function ser(el, d) {{ \
                   if (!el) return null; \
                   var node = {{nodeId: 0, backendNodeId: 0, \
                     nodeType: el.nodeType, \
                     nodeName: el.nodeName, \
                     localName: (el.localName || ''), \
                     nodeValue: el.nodeValue || '', \
                     childNodeCount: el.childNodes ? el.childNodes.length : 0}}; \
                   if (el.attributes) {{ node.attributes = []; \
                     for (var i = 0; i < el.attributes.length; i++) {{ \
                       node.attributes.push(el.attributes[i].name, \
                                            el.attributes[i].value); }} }} \
                   if (d > 0 && el.childNodes) {{ node.children = []; \
                     for (var j = 0; j < el.childNodes.length; j++) {{ \
                       var child = ser(el.childNodes[j], d - 1); \
                       if (child) node.children.push(child); }} }} \
                   return node; }} \
                 return ser(document, {depth});"
            );
            match session.page_mut().execute_sync(&script, &json!([])).await {
                Ok(mut root) => {
                    fn assign_ids(node: &mut Value, next: &mut i64) {
                        *next += 1;
                        node["nodeId"] = json!(*next);
                        node["backendNodeId"] = json!(*next);
                        if let Some(children) =
                            node.get_mut("children").and_then(|v| v.as_array_mut())
                        {
                            for child in children {
                                assign_ids(child, next);
                            }
                        }
                    }
                    let mut next = 0i64;
                    assign_ids(&mut root, &mut next);
                    ok(json!({"root": root}))
                }
                Err(e) => err(-32000, e.to_string()),
            }
        }
        "DOM.querySelector" | "DOM.querySelectorAll" => {
            let selector = match params.get("selector").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => return invalid("selector required"),
            };
            match session.page_mut().find_elements(
                "css selector",
                &selector,
                &FindScope::Document,
            ) {
                Ok(ids) => {
                    let mut node_ids = Vec::new();
                    for id in &ids {
                        session.cdp_next_node += 1;
                        let node_id = session.cdp_next_node;
                        session.cdp_nodes.insert(node_id, id.clone());
                        node_ids.push(node_id);
                    }
                    if method == "DOM.querySelector" {
                        ok(json!({"nodeId": node_ids.first().copied().unwrap_or(0)}))
                    } else {
                        ok(json!({"nodeIds": node_ids}))
                    }
                }
                Err(e) => err(-32000, e.to_string()),
            }
        }
        "DOM.describeNode" | "DOM.getOuterHTML" | "DOM.focus"
        | "DOM.getBoxModel" | "DOM.scrollIntoViewIfNeeded"
        | "DOM.getContentQuads" => {
            // Node identity by nodeId, backendNodeId or
            // objectId (round 5m: Puppeteer sends objectId).
            let object_id = params
                .get("objectId")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let backend_id = params
                .get("backendNodeId")
                .and_then(|v| v.as_i64());
            let node_id_param =
                params.get("nodeId").and_then(|v| v.as_i64());
            // Resolve to a JS argument: element marker or
            // page-stored object marker, unwrapped in script.
            let (arg, node_id) = if let Some(object_id) = &object_id {
                match session.cdp_objects.get(object_id).cloned() {
                    Some(value) => {
                        let existing = session
                            .cdp_backend_nodes
                            .iter()
                            .find(|(_, stored)| *stored == object_id)
                            .map(|(id, _)| *id);
                        let node_id = match existing {
                            Some(id) => id,
                            None => {
                                session.cdp_next_node += 1;
                                let id = session.cdp_next_node;
                                session.cdp_backend_nodes
                                    .insert(id, object_id.clone());
                                id
                            }
                        };
                        (value, node_id)
                    }
                    None => {
                        return err(
                            -32000,
                            format!("no object {object_id:?}"),
                        )
                    }
                }
            } else if let Some(id) = backend_id.or(node_id_param) {
                if let Some(element_id) =
                    session.cdp_nodes.get(&id).cloned()
                {
                    (json!({crate::ELEMENT_KEY: element_id}), id)
                } else if let Some(stored) =
                    session.cdp_backend_nodes.get(&id).cloned()
                {
                    match session.cdp_objects.get(&stored).cloned() {
                        Some(value) => (value, id),
                        None => {
                            return err(
                                -32000,
                                format!("no node {id}"),
                            )
                        }
                    }
                } else {
                    return err(-32000, format!("no node {id}"));
                }
            } else {
                return invalid(
                    "nodeId, backendNodeId or objectId required",
                );
            };
            let run = |body: &str| {
                let script = format!(
                    "{CDP_STORE_RESULT_JS} \
                     var el = __rapidonCdpUnwrap(arguments[0]); {body}"
                );
                let args = json!([arg.clone()]);
                (script, args)
            };
            match method {
                "DOM.getOuterHTML" => {
                    let (script, args) =
                        run("return el.outerHTML;");
                    match session
                        .page_mut()
                        .execute_sync(&script, &args)
                        .await
                    {
                        Ok(v) => ok(json!({"outerHTML": v})),
                        Err(e) => err(-32000, e.to_string()),
                    }
                }
                "DOM.focus" | "DOM.scrollIntoViewIfNeeded" => {
                    let body = if method == "DOM.focus" {
                        "el.focus(); return true;"
                    } else {
                        "el.scrollIntoView(); return true;"
                    };
                    let (script, args) = run(body);
                    match session
                        .page_mut()
                        .execute_sync(&script, &args)
                        .await
                    {
                        Ok(_) => ok(json!({})),
                        Err(e) => err(-32000, e.to_string()),
                    }
                }
                "DOM.getBoxModel" | "DOM.getContentQuads" => {
                    let (script, args) = run(
                        "var r = el.getBoundingClientRect(); \
                         return {x: r.x, y: r.y, \
                                 width: r.width, height: r.height};",
                    );
                    match session
                        .page_mut()
                        .execute_sync(&script, &args)
                        .await
                    {
                        Ok(v) => {
                            let (x, y, w, h) = (
                                v["x"].as_f64().unwrap_or(0.0),
                                v["y"].as_f64().unwrap_or(0.0),
                                v["width"].as_f64().unwrap_or(0.0),
                                v["height"].as_f64().unwrap_or(0.0),
                            );
                            let quad = json!([
                                x, y, x + w, y, x + w, y + h, x, y + h
                            ]);
                            if method == "DOM.getContentQuads" {
                                ok(json!({"quads": [quad]}))
                            } else {
                                ok(json!({"model": {
                                    "content": quad, "padding": quad,
                                    "border": quad, "margin": quad,
                                    "width": w as i64,
                                    "height": h as i64,
                                }}))
                            }
                        }
                        Err(e) => err(-32000, e.to_string()),
                    }
                }
                _ => {
                    // describeNode
                    let (script, args) = run(
                        "var attrs = []; \
                         if (el.attributes) { \
                           for (var i = 0; i < el.attributes.length; i++) \
                             attrs.push(el.attributes[i].name, \
                                        el.attributes[i].value); } \
                         return {nodeName: el.nodeName, \
                                 localName: el.localName || '', \
                                 nodeType: el.nodeType, \
                                 nodeValue: el.nodeValue || '', \
                                 childNodeCount: el.childNodes \
                                   ? el.childNodes.length : 0, \
                                 attributes: attrs};",
                    );
                    match session
                        .page_mut()
                        .execute_sync(&script, &args)
                        .await
                    {
                        Ok(v) => ok(json!({"node": {
                            "nodeId": node_id,
                            "backendNodeId": node_id,
                            "nodeType": v["nodeType"],
                            "nodeName": v["nodeName"],
                            "localName": v["localName"],
                            "nodeValue": v["nodeValue"],
                            "childNodeCount": v["childNodeCount"],
                            "attributes": v["attributes"],
                        }})),
                        Err(e) => err(-32000, e.to_string()),
                    }
                }
            }
        }
        "DOM.resolveNode" => {
            // backendNodeId/nodeId -> RemoteObject in the
            // requested context (single realm, declared).
            let id = params
                .get("backendNodeId")
                .and_then(|v| v.as_i64())
                .or_else(|| params.get("nodeId").and_then(|v| v.as_i64()));
            let Some(id) = id else {
                return invalid("backendNodeId or nodeId required");
            };
            if let Some(stored) =
                session.cdp_backend_nodes.get(&id).cloned()
            {
                match session.cdp_objects.get(&stored).cloned() {
                    Some(value) => {
                        // Mint a fresh objectId aliasing the
                        // same page object (round 5m): clients
                        // release the original handle after
                        // adopting, and the adopted handle must
                        // survive that release. Single realm,
                        // distinct protocol identities.
                        session.cdp_next_object += 1;
                        let alias = format!(
                            "rapidon-cdp-obj-alias-{}",
                            session.cdp_next_object
                        );
                        let alias_json =
                            serde_json::to_string(&alias)
                                .unwrap_or_default();
                        let script = format!(
                            "{CDP_STORE_RESULT_JS}                              var __v = __rapidonCdpUnwrap(                                arguments[0]);                              globalThis.__rapidonCdpObjects =                                globalThis.__rapidonCdpObjects || {{}};                              globalThis.__rapidonCdpObjects[{alias_json}]                                = __v;                              return {{__rapidonCdpObject: {alias_json},                                __rapidonType: typeof __v,                                __rapidonSubtype: Array.isArray(__v)                                  ? 'array'                                  : (__v && (__v.nodeType === 1                                      || __v.nodeType === 9)                                    ? 'node' : null),                                __rapidonClass: (__v && __v.constructor                                  && __v.constructor.name) || 'Object',                                __rapidonDescription: __v                                  && __v.nodeType === 9 ? '#document'                                  : (__v && __v.nodeType === 1                                    ? String(__v.nodeName || '')                                      .toLowerCase()                                    : String(__v))}};"
                        );
                        let args = json!([value]);
                        match session
                            .page_mut()
                            .execute_sync(&script, &args)
                            .await
                        {
                            Ok(marker) => {
                                let remote = remote_object(
                                    session, marker, false,
                                )
                                .await;
                                ok(json!({"object": remote}))
                            }
                            Err(e) => err(-32000, e.to_string()),
                        }
                    }
                    None => err(-32000, format!("no node {id}")),
                }
            } else if let Some(element_id) =
                session.cdp_nodes.get(&id).cloned()
            {
                let script = format!(
                    "{CDP_STORE_RESULT_JS} \
                     return __rapidonCdpStore(arguments[0]);"
                );
                let args = json!([{crate::ELEMENT_KEY: element_id}]);
                match session
                    .page_mut()
                    .execute_sync(&script, &args)
                    .await
                {
                    Ok(value) => {
                        let remote =
                            remote_object(session, value, false).await;
                        ok(json!({"object": remote}))
                    }
                    Err(e) => err(-32000, e.to_string()),
                }
            } else {
                err(-32000, format!("no node {id}"))
            }
        }
        "DOM.requestNode" => {
            let object_id = params
                .get("objectId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let element_id = session
                .cdp_objects
                .get(object_id)
                .and_then(|v| v.get(crate::ELEMENT_KEY))
                .and_then(|v| v.as_str())
                .map(|v| v.to_string());
            if let Some(element_id) = element_id {
                session.cdp_next_node += 1;
                let node_id = session.cdp_next_node;
                session.cdp_nodes.insert(node_id, element_id);
                ok(json!({"nodeId": node_id}))
            } else if session.cdp_objects.contains_key(object_id) {
                // Page-stored node (document/element): backend
                // identity over the stored object.
                session.cdp_next_node += 1;
                let node_id = session.cdp_next_node;
                session
                    .cdp_backend_nodes
                    .insert(node_id, object_id.to_string());
                ok(json!({"nodeId": node_id}))
            } else {
                err(-32000, format!("no node object {object_id:?}"))
            }
        }
        // -- Network / Storage --------------------------------------
        "Network.enable" | "Network.disable" => ok(json!({})),
        "Network.setCacheDisabled" => {
            let disabled = params
                .get("cacheDisabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            session.page_mut().set_cache_bypass(disabled);
            ok(json!({}))
        }
        "Network.setBypassServiceWorker" => {
            let bypass = params
                .get("bypass")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            session.page_mut().set_bypass_service_worker(bypass);
            ok(json!({}))
        }
        "Network.getCookies" | "Storage.getCookies" => {
            let cookies: Vec<Value> = session
                .page_mut()
                .cookies()
                .iter()
                .map(cookie_cdp)
                .collect();
            ok(json!({"cookies": cookies}))
        }
        "Network.getAllCookies" => {
            let cookies: Vec<Value> = session
                .page_mut()
                .cookies()
                .iter()
                .map(cookie_cdp)
                .collect();
            ok(json!({"cookies": cookies}))
        }
        "Network.setCookie" => match parse_cookie(params) {
            Ok(cookie) => match session.page_mut().add_cookie(&cookie) {
                Ok(()) => ok(json!({"success": true})),
                Err(e) => ok(json!({"success": false, "errorText": e.to_string()})),
            },
            Err(e) => e,
        },
        "Network.setCookies" | "Storage.setCookies" => {
            let mut success = true;
            if let Some(cookies) = params.get("cookies").and_then(|v| v.as_array()) {
                for item in cookies {
                    match parse_cookie(item) {
                        Ok(cookie) => {
                            if session.page_mut().add_cookie(&cookie).is_err() {
                                success = false;
                            }
                        }
                        Err(_) => success = false,
                    }
                }
            }
            if method.starts_with("Storage") {
                ok(json!({}))
            } else {
                ok(json!({"success": success}))
            }
        }
        "Network.deleteCookies" => {
            if let Some(name) = params.get("name").and_then(|v| v.as_str()) {
                session.page_mut().delete_cookie(name);
            }
            ok(json!({}))
        }
        "Network.clearBrowserCookies" | "Storage.clearCookies" => {
            session.page_mut().delete_all_cookies();
            ok(json!({}))
        }
        "Network.setExtraHTTPHeaders" => {
            let mut headers = std::collections::HashMap::new();
            if let Some(map) = params.get("headers").and_then(|v| v.as_object()) {
                for (k, v) in map {
                    if let Some(v) = v.as_str() {
                        headers.insert(k.clone(), v.to_string());
                    }
                }
            }
            session.page_mut().set_extra_http_headers(headers).await;
            ok(json!({}))
        }
        "Network.emulateNetworkConditions" => {
            // Real (round 5k): offline/latency/throughput into the
            // same InterceptState + engine pacing the BiDi and
            // WebDriver network-conditions surfaces use. CDP
            // throughput is bytes/sec; -1/0 = unlimited.
            let offline = params
                .get("offline")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let latency_ms = params
                .get("latency")
                .and_then(|v| v.as_f64())
                .map(|v| v.max(0.0) as u64)
                .unwrap_or(0);
            let bps = |key: &str| -> u64 {
                params
                    .get(key)
                    .and_then(|v| v.as_f64())
                    .filter(|v| *v > 0.0)
                    .map(|v| v as u64)
                    .unwrap_or(0)
            };
            {
                let mut state = session.browser.intercept().lock().unwrap();
                state.offline = offline;
                state.latency_ms = latency_ms;
                state.download_bps = bps("downloadThroughput");
                state.upload_bps = bps("uploadThroughput");
            }
            session.browser.emulation().lock().unwrap().offline = offline;
            session.sync_interception_engine();
            for window in &mut session.windows {
                window.page.sync_network_conditions();
            }
            session.apply_emulation_all();
            ok(json!({}))
        }
        "Storage.getUsageAndQuota" => {
            let origin = params
                .get("origin")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            // Real usage: web-storage bytes for the current
            // document origin (the engine's storage surface).
            let usage = session
                .page_mut()
                .execute_sync(
                    "let total = 0; \
                     for (const store of [localStorage, sessionStorage]) { \
                       try { for (let i = 0; i < store.length; i++) { \
                         const k = store.key(i); \
                         total += (k.length + \
                           (store.getItem(k) || '').length) * 2; \
                       } } catch (e) {} \
                     } \
                     return total;",
                    &json!([]),
                )
                .await
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let override_quota =
                session.cdp_storage_quotas.get(&origin).copied();
            ok(json!({
                "usage": usage,
                "quota": override_quota.unwrap_or(10.0 * 1024.0 * 1024.0),
                "overrideActive": override_quota.is_some(),
                "usageBreakdown": [
                    {"storageType": "local_storage", "usage": usage}
                ],
            }))
        }
        "Storage.setQuotaForOrigin" => {
            let origin = params
                .get("origin")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            match params.get("quotaSize").and_then(|v| v.as_f64()) {
                Some(quota) if quota > 0.0 => {
                    session.cdp_storage_quotas.insert(origin, quota);
                    ok(json!({}))
                }
                _ => {
                    session.cdp_storage_quotas.remove(&origin);
                    ok(json!({}))
                }
            }
        }
        "Storage.clearDataForOrigin" => {
            // Cookies for the current origin + web storage.
            session.page_mut().delete_all_cookies();
            let _ = session
                .page_mut()
                .execute_sync(
                    "try { localStorage.clear(); } catch (e) {} \
                     try { sessionStorage.clear(); } catch (e) {} \
                     return true;",
                    &json!([]),
                )
                .await;
            ok(json!({}))
        }
        "Storage.trackCacheStorageForOrigin"
        | "Storage.trackIndexedDBForOrigin" => err(
            -32000,
            "storage content-change tracking events              (Storage.cacheStorageContentUpdated /              indexedDBContentUpdated) need a change-notification              surface RAPIDON does not have",
        ),
        // -- IO ------------------------------------------------------
        "IO.read" => {
            let handle = params
                .get("handle")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0)
                as usize;
            let size = params.get("size").and_then(|v| v.as_u64());
            match session.cdp_streams.get(handle) {
                Some(bytes) => {
                    let start = offset.min(bytes.len());
                    let end = size
                        .map(|s| (start + s as usize).min(bytes.len()))
                        .unwrap_or(bytes.len());
                    ok(json!({
                        "base64Encoded": true,
                        "data": base64::engine::general_purpose::STANDARD
                            .encode(&bytes[start..end]),
                        "eof": end >= bytes.len(),
                    }))
                }
                None => err(-32000, format!("no stream handle {handle:?}")),
            }
        }
        "IO.close" => {
            let handle = params
                .get("handle")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            session.cdp_streams.remove(handle);
            ok(json!({}))
        }
        // -- Input ---------------------------------------------------
        "Input.dispatchMouseEvent" => {
            let kind = params.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let x = params.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let y = params.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let button = match params.get("button").and_then(|v| v.as_str()) {
                Some("right") => 2,
                Some("middle") => 1,
                _ => 0,
            };
            let actions = match kind {
                "mouseMoved" => json!([{"type": "pointerMove", "x": x, "y": y}]),
                "mousePressed" => json!([
                    {"type": "pointerMove", "x": x, "y": y},
                    {"type": "pointerDown", "button": button},
                ]),
                "mouseReleased" => json!([
                    {"type": "pointerMove", "x": x, "y": y},
                    {"type": "pointerUp", "button": button},
                ]),
                "mouseWheel" => json!([{
                    "type": "scroll", "x": x, "y": y,
                    "deltaX": params.get("deltaX").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    "deltaY": params.get("deltaY").and_then(|v| v.as_f64()).unwrap_or(0.0),
                }]),
                _ => return invalid(format!("mouse event type {kind:?}")),
            };
            let source_type = if kind == "mouseWheel" { "wheel" } else { "pointer" };
            let payload = json!({"actions": [{
                "type": source_type, "id": "cdp-mouse",
                "parameters": {"pointerType": "mouse"},
                "actions": actions,
            }]});
            match session.page_mut().perform_actions(&payload).await {
                Ok(()) => ok(json!({})),
                Err(e) => err(-32000, e.to_string()),
            }
        }
        "Input.dispatchKeyEvent" => {
            let kind = params.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let text = params
                .get("text")
                .and_then(|v| v.as_str())
                .filter(|t| !t.is_empty())
                .or_else(|| params.get("key").and_then(|v| v.as_str()))
                .unwrap_or("");
            let mut key_actions = Vec::new();
            for ch in text.chars() {
                if kind == "keyDown" || kind == "rawKeyDown" || kind == "char" {
                    key_actions.push(json!({"type": "keyDown", "value": ch.to_string()}));
                }
                if kind == "keyUp" || kind == "char" {
                    key_actions.push(json!({"type": "keyUp", "value": ch.to_string()}));
                }
            }
            let payload = json!({"actions": [{
                "type": "key", "id": "cdp-keys", "actions": key_actions,
            }]});
            match session.page_mut().perform_actions(&payload).await {
                Ok(()) => ok(json!({})),
                Err(e) => err(-32000, e.to_string()),
            }
        }
        "Input.dispatchTouchEvent" => {
            let kind = params.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let points = params
                .get("touchPoints")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let (x, y) = points
                .first()
                .map(|p| {
                    (
                        p.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
                        p.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    )
                })
                .unwrap_or((0.0, 0.0));
            let actions = match kind {
                "touchStart" => json!([
                    {"type": "pointerMove", "x": x, "y": y},
                    {"type": "pointerDown", "button": 0},
                ]),
                "touchMove" => json!([{"type": "pointerMove", "x": x, "y": y}]),
                "touchEnd" => json!([{"type": "pointerUp", "button": 0}]),
                "touchCancel" => json!([{"type": "pointerCancel"}]),
                _ => return invalid(format!("touch event type {kind:?}")),
            };
            let payload = json!({"actions": [{
                "type": "pointer", "id": "cdp-touch",
                "parameters": {"pointerType": "touch"},
                "actions": actions,
            }]});
            match session.page_mut().perform_actions(&payload).await {
                Ok(()) => ok(json!({})),
                Err(e) => err(-32000, e.to_string()),
            }
        }
        "Input.insertText" => {
            let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("");
            // Insert at the caret through the native prototype
            // setter (round 5m): el.value += would run React's
            // own value-tracker setter first and its input
            // handler would dedupe, so onChange never fired.
            let script = format!(
                "var el = document.activeElement; var text = {}; \
                 if (el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') \
                     && !el.disabled && !el.readOnly) {{ \
                   var proceed = true; \
                   try {{ proceed = el.dispatchEvent(new InputEvent( \
                     'beforeinput', {{bubbles: true, composed: true, \
                       cancelable: true, data: text, \
                       inputType: 'insertText'}})); }} catch (e) {{}} \
                   if (proceed) {{ \
                     var value = String(el.value); \
                     var start = el.selectionStart, end = el.selectionEnd; \
                     if (start === null || start === undefined) \
                       {{ start = end = value.length; }} \
                     var next = value.slice(0, start) + text \
                       + value.slice(end); \
                     var proto = el.tagName === 'TEXTAREA' \
                       ? window.HTMLTextAreaElement.prototype \
                       : window.HTMLInputElement.prototype; \
                     var desc = Object.getOwnPropertyDescriptor( \
                       proto, 'value'); \
                     if (desc && desc.set) desc.set.call(el, next); \
                     else el.value = next; \
                     try {{ el.setSelectionRange( \
                       start + text.length, start + text.length); }} \
                     catch (e) {{}} \
                     try {{ el.dispatchEvent(new InputEvent('input', \
                       {{bubbles: true, composed: true, data: text, \
                         inputType: 'insertText'}})); }} \
                     catch (e) {{ el.dispatchEvent( \
                       new Event('input', {{bubbles: true}})); }} \
                   }} \
                 }} else if (el && el.isContentEditable) {{ \
                   document.execCommand \
                     && document.execCommand('insertText', false, text); \
                 }} return true;",
                serde_json::to_string(text).unwrap_or_default()
            );
            match session.page_mut().execute_sync(&script, &json!([])).await {
                Ok(_) => ok(json!({})),
                Err(e) => err(-32000, e.to_string()),
            }
        }
        // -- Emulation ----------------------------------------------
        "Emulation.setDeviceMetricsOverride" => {
            let width = params.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let height =
                params.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0);
            if width > 0.0 && height > 0.0 {
                session.page_mut().set_viewport(width as f32, height as f32);
                session.page_mut().set_screen(width as f32, height as f32);
                session.screen = (width as f32, height as f32);
            }
            ok(json!({}))
        }
        "Emulation.clearDeviceMetricsOverride" => {
            session.page_mut().set_viewport(1280.0, 800.0);
            ok(json!({}))
        }
        "Emulation.setUserAgentOverride" => {
            // UA is fixed at session launch in RAPIDON identity;
            // accept only a matching UA, reject a different one
            // honestly instead of faking it.
            let ua = params
                .get("userAgent")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if ua.is_empty() || ua == session.browser.user_agent() {
                ok(json!({}))
            } else {
                err(
                    -32000,
                    "userAgent override after launch is not supported; \
                     set rapidon:options platform/browserVersion at \
                     session creation",
                )
            }
        }
        "Emulation.setTouchEmulationEnabled" => {
            let enabled = params
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let points = if enabled {
                Some(
                    params
                        .get("maxTouchPoints")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1) as u32,
                )
            } else {
                Some(0)
            };
            session.page_mut().set_touch_points(points);
            ok(json!({}))
        }
        "Emulation.setGeolocationOverride" => {
            let latitude = params.get("latitude").and_then(|v| v.as_f64());
            let longitude = params.get("longitude").and_then(|v| v.as_f64());
            let geo = match (latitude, longitude) {
                (Some(latitude), Some(longitude)) => {
                    Some(rapidon_engine::Geolocation {
                        latitude,
                        longitude,
                        accuracy: params
                            .get("accuracy")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0),
                        altitude: None,
                    })
                }
                _ => None,
            };
            match session.page_mut().set_geolocation(geo) {
                Ok(()) => ok(json!({})),
                Err(e) => invalid(e.to_string()),
            }
        }
        "Emulation.setLocaleOverride" => {
            let locale = params
                .get("locale")
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
                .map(|v| v.to_string());
            match session.page_mut().set_locale(locale).await {
                Ok(()) => ok(json!({})),
                Err(e) => invalid(e.to_string()),
            }
        }
        "Emulation.setTimezoneOverride" => {
            let timezone = params
                .get("timezoneId")
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
                .map(|v| v.to_string());
            match session.page_mut().set_timezone(timezone) {
                Ok(()) => ok(json!({})),
                Err(e) => invalid(e.to_string()),
            }
        }
        "Emulation.setEmulatedMedia" => {
            let mut dark = false;
            let mut reduced = false;
            if let Some(features) =
                params.get("features").and_then(|v| v.as_array())
            {
                for feature in features {
                    match (
                        feature.get("name").and_then(|v| v.as_str()),
                        feature.get("value").and_then(|v| v.as_str()),
                    ) {
                        (Some("prefers-color-scheme"), Some("dark")) => {
                            dark = true
                        }
                        (Some("prefers-reduced-motion"), Some("reduce")) => {
                            reduced = true
                        }
                        _ => {}
                    }
                }
            }
            session.page_mut().set_media_preferences(dark, reduced);
            ok(json!({}))
        }
        // Declared protocol no-ops: headless focus is always
        // emulated, scrollbars are not rasterized, and CPU
        // throttling has no engine surface (rate 1 = no-op;
        // other rates are rejected honestly below).
        "Emulation.setCPUThrottlingRate" => {
            let rate = params.get("rate").and_then(|v| v.as_f64()).unwrap_or(1.0);
            if (rate - 1.0).abs() < f64::EPSILON {
                ok(json!({}))
            } else {
                err(
                    -32000,
                    "CPU throttling has no engine surface in RAPIDON",
                )
            }
        }
        "Emulation.setFocusEmulationEnabled"
        | "Emulation.setScrollbarsHidden" => ok(json!({})),
        // -- ServiceWorker dispatch (round 5k) ---------------------
        "ServiceWorker.deliverPushMessage"
        | "ServiceWorker.dispatchSyncEvent"
        | "ServiceWorker.dispatchPeriodicSyncEvent" => {
            let kind = match method {
                "ServiceWorker.deliverPushMessage" => "push",
                "ServiceWorker.dispatchSyncEvent" => "sync",
                _ => "periodicsync",
            };
            let origin = params
                .get("origin")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let registration_id = params
                .get("registrationId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let scope = if registration_id.contains("://") {
                registration_id.to_string()
            } else {
                String::new()
            };
            let payload = json!({
                "data": params.get("data").cloned().unwrap_or(Value::Null),
                "tag": params.get("tag").cloned().unwrap_or(Value::Null),
                "lastChance": params
                    .get("lastChance")
                    .cloned()
                    .unwrap_or(json!(false)),
            });
            let script = "var __cb = arguments[arguments.length - 1]; \
                if (typeof globalThis.__obscura_sw_dispatch !== 'function') { \
                  __cb({error: 'service worker dispatch unavailable'}); \
                } else { \
                  globalThis.__obscura_sw_dispatch(\
                    arguments[0], arguments[1], arguments[2], arguments[3])\
                    .then(function(r) { __cb(r); }, \
                          function(e) { __cb({error: String(e)}); }); \
                }";
            let args = json!([kind, scope, origin, payload]);
            match session
                .page_mut()
                .execute_async(script, &args, Duration::from_secs(15))
                .await
            {
                Ok(value) => {
                    if let Some(error) =
                        value.get("error").and_then(|v| v.as_str())
                    {
                        err(-32000, error.to_string())
                    } else {
                        ok(json!({}))
                    }
                }
                Err(e) => err(-32000, e.to_string()),
            }
        }

        // -- Fetch (round 5k: real request/response/auth pause) --
        "Fetch.enable" => {
            let mut patterns: Vec<(String, String)> = Vec::new();
            if let Some(items) =
                params.get("patterns").and_then(|v| v.as_array())
            {
                for item in items {
                    let pattern = item
                        .get("urlPattern")
                        .and_then(|v| v.as_str())
                        .unwrap_or("*")
                        .to_string();
                    let stage = item
                        .get("requestStage")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Request")
                        .to_string();
                    if stage != "Request" && stage != "Response" {
                        return invalid(format!(
                            "Fetch pattern requestStage must be \
                             Request/Response, got {stage:?}"
                        ));
                    }
                    patterns.push((pattern, stage));
                }
            }
            if patterns.is_empty() {
                patterns.push(("*".to_string(), "Request".to_string()));
            }
            let handle_auth = params
                .get("handleAuthRequests")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            {
                let mut guard =
                    session.browser.intercept().lock().unwrap();
                guard.cdp_fetch_patterns = patterns;
                guard.cdp_fetch_handle_auth = handle_auth;
                guard.enabled = true;
            }
            for window in &mut session.windows {
                window.page.wire_interception();
            }
            ok(json!({}))
        }
        "Fetch.disable" => {
            let paused: Vec<_> = {
                let mut guard =
                    session.browser.intercept().lock().unwrap();
                guard.cdp_fetch_patterns.clear();
                guard.cdp_fetch_handle_auth = false;
                let ids: Vec<String> = guard
                    .bidi_paused
                    .iter()
                    .filter(|(_, paused)| paused.cdp)
                    .map(|(id, _)| id.clone())
                    .collect();
                ids.into_iter()
                    .filter_map(|id| guard.bidi_paused.remove(&id))
                    .collect()
            };
            for paused in paused {
                let resolution = match paused.phase.as_str() {
                    "responseStarted" => {
                        rapidon_engine::InterceptResolution::ContinueResponse {
                            status: None,
                            headers: None,
                        }
                    }
                    "authRequired" => {
                        rapidon_engine::InterceptResolution::CancelAuth
                    }
                    _ => rapidon_engine::InterceptResolution::Continue {
                        url: None,
                        method: None,
                        headers: None,
                        body: None,
                    },
                };
                let _ = paused.resolver.send(resolution);
            }
            for window in &mut session.windows {
                window.page.wire_interception();
            }
            ok(json!({}))
        }
        "Fetch.continueRequest" | "Fetch.fulfillRequest"
        | "Fetch.failRequest" | "Fetch.continueResponse"
        | "Fetch.continueWithAuth" => {
            // Normally resolved off the session thread in the
            // serve loop (the session thread is blocked inside
            // the paused navigation/fetch); reaching dispatch
            // means no such paused request exists.
            err(
                -32000,
                format!(
                    "no such paused Fetch request {:?}",
                    params
                        .get("requestId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                ),
            )
        }
        // -- Log / Console ------------------------------------------
        // Domain enable/disable bookkeeping. Audits included:
        // RAPIDON has no issue-reporting surface, so enabling
        // subscribes to a stream that honestly stays empty
        // (Puppeteer's FrameManager requires the call to
        // succeed when issues are enabled); no issues are
        // fabricated.
        "Log.enable" | "Log.disable" | "Console.enable"
        | "Console.disable" | "Debugger.enable" | "Debugger.disable"
        | "Profiler.enable" | "Profiler.disable"
        | "HeapProfiler.enable" | "HeapProfiler.disable"
        | "ServiceWorker.enable" | "ServiceWorker.disable"
        | "Security.enable" | "Security.disable"
        | "Performance.enable" | "Performance.disable"
        | "CSS.enable" | "CSS.disable" | "Overlay.enable"
        | "Overlay.disable" | "Accessibility.enable"
        | "Accessibility.disable" | "Animation.enable"
        | "Animation.disable" | "DOMDebugger.setBreakpointsActive"
        | "Inspector.enable" | "Inspector.disable"
        | "Audits.enable" | "Audits.disable" => ok(json!({})),
        _ => err(-32601, format!("'{method}' wasn't found")),
    }
}

/// Window handles embed the WebDriver session id
/// (`window-{session}` / `window-{session}-{n}`), so a CDP
/// targetId/sessionId routes back to its session.
fn session_from_target(target: &str) -> Option<String> {
    let rest = target.strip_prefix("window-")?;
    // UUID shape 8-4-4-4-12 = 36 chars.
    if rest.len() >= 36 {
        let candidate = &rest[..36];
        if candidate.chars().filter(|c| *c == '-').count() == 4 {
            return Some(candidate.to_string());
        }
    }
    None
}

// ---------------------------------------------------------------------
// WebSocket serving
// ---------------------------------------------------------------------

/// Per-connection CDP browser-level state (round 5m, H6).
///
/// A connection is either bound to one WebDriver session
/// (`/session/{id}/cdp`, that session is its default browser
/// context) or browser-level (`/cdp`, the default context is
/// the first session this connection creates through
/// Target.createTarget without a browserContextId). Sessions
/// created through Target.createBrowserContext are registered
/// on the server as non-default contexts; every session is a
/// real isolated context (own cookies/storage/capture).
///
/// Target model: one window = one `tab` target (`tab-<handle>`)
/// with one `page` target child (`<handle>`), matching modern
/// Chrome. Puppeteer 26 auto-attaches tabs at browser level
/// with pages excluded by filter, then auto-attaches the page
/// from the tab session; Playwright auto-attaches pages
/// directly at browser level. Both flows are served by
/// honouring the TargetFilter each client sends.
#[derive(Default)]
struct CdpConn {
    discover: bool,
    discover_filter: Value,
    auto_attach: bool,
    auto_attach_filter: Value,
    default_session: Option<String>,
    /// Target ids already sent as Target.targetCreated.
    announced: std::collections::HashSet<String>,
    /// CDP session ids already sent as Target.attachedToTarget.
    attached: std::collections::HashSet<String>,
    /// Tab session id -> auto-attach filter for its page child.
    tab_auto_attach: std::collections::HashMap<String, Value>,
    /// Sessions this connection created (Browser.close scope).
    created_sessions: Vec<String>,
    manual_seq: u64,
    /// Browser.setDownloadBehavior seen before a default
    /// session existed; applied when one is created.
    pending_download_behavior: Option<Value>,
}

type CdpWriter = Arc<std::sync::Mutex<TcpStream>>;

fn cdp_send(writer: &CdpWriter, message: &Value) -> bool {
    crate::bidi::write_json_pub(&mut writer.lock().unwrap(), message)
        .is_ok()
}

/// CDP TargetFilter: entries are tried in order, the first
/// whose type matches (or is absent) decides include/exclude.
fn filter_allows(filter: &Value, target_type: &str) -> bool {
    let Some(entries) = filter.as_array() else {
        return true;
    };
    for entry in entries {
        let kind = entry.get("type").and_then(|v| v.as_str());
        if kind.is_none() || kind == Some(target_type) {
            return !entry
                .get("exclude")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        }
    }
    true
}

/// All page targets as (session id, window index, targetInfo).
/// `only_session` scopes to one session (bound endpoint).
/// Non-default browser contexts always carry their
/// browserContextId. Default-context pages omit it, as in
/// Chrome (Puppeteer keys its default context on the
/// omission) — unless `include_default_context`, for
/// clients that sent no TargetFilter at all: Playwright
/// detaches any target without a browserContextId and maps
/// an unknown id to its default context.
fn page_targets(
    server: &Arc<Server>,
    only_session: Option<&str>,
    include_default_context: bool,
) -> Vec<(String, usize, Value)> {
    let mut session_ids: Vec<String> = match only_session {
        Some(id) => vec![id.to_string()],
        None => server
            .sessions
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect(),
    };
    session_ids.sort();
    let contexts = server.cdp_browser_contexts.lock().unwrap().clone();
    let mut out = Vec::new();
    for sid in session_ids {
        if !server.session_exists(&sid) {
            continue;
        }
        let Ok(envelope) = server.session_command(
            &sid,
            Op::Cdp {
                method: "Target.getTargets".to_string(),
                params: json!({}),
            },
        ) else {
            continue;
        };
        let Some(targets) = envelope
            .get("result")
            .and_then(|r| r.get("targetInfos"))
            .and_then(|t| t.as_array())
        else {
            continue;
        };
        for (index, target) in targets.iter().enumerate() {
            let mut info = target.clone();
            if include_default_context || contexts.contains(&sid) {
                info["browserContextId"] = json!(sid);
            }
            out.push((sid.clone(), index, info));
        }
    }
    out
}

fn tab_info_of(page_info: &Value, index: usize) -> Value {
    let handle = page_info["targetId"].as_str().unwrap_or("");
    let mut info = json!({
        "targetId": format!("tab-{handle}"),
        "type": "tab",
        "title": page_info["title"].clone(),
        "url": page_info["url"].clone(),
        "attached": true,
        "canAccessOpener": true,
        "embedderData": {
            "tabStripIndex": index,
            "tabActive": false,
            "tabPinned": false,
        },
    });
    if let Some(context) = page_info.get("browserContextId") {
        info["browserContextId"] = context.clone();
    }
    info
}

/// Emit targetCreated / attachedToTarget for every target the
/// connection's discover/auto-attach state now covers and has
/// not been told about yet.
fn announce_targets(
    server: &Arc<Server>,
    writer: &CdpWriter,
    conn: &mut CdpConn,
    only_session: Option<&str>,
) -> bool {
    let include_default_context = conn.auto_attach_filter.is_null()
        && conn.discover_filter.is_null();
    for (_sid, index, page_info) in
        page_targets(server, only_session, include_default_context)
    {
        let page_id = page_info["targetId"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if page_id.is_empty() {
            continue;
        }
        let tab_info = tab_info_of(&page_info, index);
        let tab_id = tab_info["targetId"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if conn.discover {
            for info in [&tab_info, &page_info] {
                let kind = info["type"].as_str().unwrap_or("");
                let id = info["targetId"].as_str().unwrap_or("");
                if filter_allows(&conn.discover_filter, kind)
                    && conn.announced.insert(id.to_string())
                {
                    let event = json!({
                        "method": "Target.targetCreated",
                        "params": {"targetInfo": info},
                    });
                    if !cdp_send(writer, &event) {
                        return false;
                    }
                }
            }
        }
        if conn.auto_attach
            && filter_allows(&conn.auto_attach_filter, "tab")
            && conn.attached.insert(tab_id.clone())
        {
            let event = json!({
                "method": "Target.attachedToTarget",
                "params": {
                    "sessionId": tab_id,
                    "targetInfo": tab_info,
                    "waitingForDebugger": false,
                },
            });
            if !cdp_send(writer, &event) {
                return false;
            }
        }
        // Page child: through the tab session when the client
        // auto-attached there (Puppeteer, whose browser-level
        // filter excludes pages), else directly at browser
        // level when its filter includes pages (Playwright
        // sends no filter and expects page targets there, as
        // in Chrome). One session id, attached once.
        let via_tab = conn
            .tab_auto_attach
            .get(&tab_id)
            .map(|filter| filter_allows(filter, "page"))
            .unwrap_or(false);
        if via_tab && conn.attached.insert(page_id.clone()) {
            let event = json!({
                "method": "Target.attachedToTarget",
                "sessionId": tab_id,
                "params": {
                    "sessionId": page_id,
                    "targetInfo": page_info,
                    "waitingForDebugger": false,
                },
            });
            if !cdp_send(writer, &event) {
                return false;
            }
        } else if conn.auto_attach
            && filter_allows(&conn.auto_attach_filter, "page")
            && conn.attached.insert(page_id.clone())
        {
            let event = json!({
                "method": "Target.attachedToTarget",
                "params": {
                    "sessionId": page_id,
                    "targetInfo": page_info,
                    "waitingForDebugger": false,
                },
            });
            if !cdp_send(writer, &event) {
                return false;
            }
        }
    }
    true
}

/// Detached/destroyed events for one closed window.
fn announce_target_gone(
    writer: &CdpWriter,
    conn: &mut CdpConn,
    page_handle: &str,
) -> bool {
    let tab_id = format!("tab-{page_handle}");
    if conn.attached.remove(page_handle) {
        let mut event = json!({
            "method": "Target.detachedFromTarget",
            "params": {
                "sessionId": page_handle,
                "targetId": page_handle,
            },
        });
        if conn.attached.contains(&tab_id) {
            event["sessionId"] = json!(tab_id);
        }
        if !cdp_send(writer, &event) {
            return false;
        }
    }
    if conn.announced.remove(page_handle) {
        let event = json!({
            "method": "Target.targetDestroyed",
            "params": {"targetId": page_handle},
        });
        if !cdp_send(writer, &event) {
            return false;
        }
    }
    if conn.attached.remove(&tab_id) {
        let event = json!({
            "method": "Target.detachedFromTarget",
            "params": {"sessionId": tab_id, "targetId": tab_id},
        });
        if !cdp_send(writer, &event) {
            return false;
        }
    }
    if conn.announced.remove(&tab_id) {
        let event = json!({
            "method": "Target.targetDestroyed",
            "params": {"targetId": tab_id},
        });
        if !cdp_send(writer, &event) {
            return false;
        }
    }
    conn.tab_auto_attach.remove(&tab_id);
    true
}

/// Parse a CDP session id this driver issued:
/// `<handle>`, `tab-<handle>`, either with a `#manual-<n>`
/// suffix from Target.attachToTarget. Returns
/// (WebDriver session id, window handle, is_tab).
fn parse_cdp_session_id(
    session_id: &str,
) -> Option<(String, String, bool)> {
    let base = match session_id.split_once("#manual-") {
        Some((base, _)) => base,
        None => session_id,
    };
    let (handle, is_tab) = match base.strip_prefix("tab-") {
        Some(handle) => (handle, true),
        None => (base, false),
    };
    let owner = session_from_target(handle)?;
    Some((owner, handle.to_string(), is_tab))
}

fn cdp_error(
    id: &Value,
    reply_session: Option<&str>,
    code: i64,
    message: impl Into<String>,
) -> Value {
    let mut response = json!({
        "id": id,
        "error": {"code": code, "message": message.into()},
    });
    if let Some(session_id) = reply_session {
        response["sessionId"] = json!(session_id);
    }
    response
}

fn cdp_result(
    id: &Value,
    reply_session: Option<&str>,
    result: Value,
) -> Value {
    let mut response = json!({"id": id, "result": result});
    if let Some(session_id) = reply_session {
        response["sessionId"] = json!(session_id);
    }
    response
}

/// Serve one CDP WebSocket. `session_id` binds to an existing
/// WebDriver session; `None` is the browser-level endpoint.
/// Browser-level Target/Browser methods are served by this
/// connection layer (round 5m) on both endpoints; page
/// methods route by CDP sessionId to the owning window.
pub(crate) fn serve(
    server: Arc<Server>,
    mut stream: TcpStream,
    initial: Vec<u8>,
    session_id: Option<String>,
    host: Option<String>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    // Writes are shared with blocking-command threads (round 5k).
    let writer: CdpWriter = Arc::new(std::sync::Mutex::new(
        stream.try_clone().expect("clone cdp stream"),
    ));
    let mut buffer = initial;
    let bound_session = session_id;
    let mut conn = CdpConn::default();
    if let Some(bound) = &bound_session {
        conn.default_session = Some(bound.clone());
    }
    // Dialog announced state per WebDriver session.
    let mut dialog_announced: std::collections::HashMap<String, bool> =
        std::collections::HashMap::new();
    let mut fragment = String::new();
    'connection: loop {
        // Sessions whose dialog/Fetch events this connection
        // forwards: the bound/default session plus every
        // browser context it created.
        let mut event_sessions: Vec<String> = Vec::new();
        if let Some(id) = &bound_session {
            event_sessions.push(id.clone());
        }
        if let Some(id) = &conn.default_session {
            if !event_sessions.contains(id) {
                event_sessions.push(id.clone());
            }
        }
        for id in &conn.created_sessions {
            if !event_sessions.contains(id) {
                event_sessions.push(id.clone());
            }
        }
        for id in &event_sessions {
            let Some(shared) = server
                .shared_sessions
                .lock()
                .unwrap()
                .get(id)
                .cloned()
            else {
                continue;
            };
            let handle = shared.current_context.lock().unwrap().clone();
            let event_session = if conn.attached.contains(&handle) {
                Some(handle.clone())
            } else {
                None
            };
            // Dialog events (H1): poll the shared handle.
            if let Some(dialogs) = shared.dialog_handle() {
                let announced =
                    dialog_announced.get(id).copied().unwrap_or(false);
                match dialogs.pending() {
                    Some(dialog) if !announced => {
                        dialog_announced.insert(id.clone(), true);
                        let mut event = json!({
                            "method": "Page.javascriptDialogOpening",
                            "params": {
                                "url": "",
                                "message": dialog.message,
                                "type": dialog.kind,
                                "hasBrowserHandler": true,
                                "defaultPrompt": dialog.default_value,
                            },
                        });
                        if let Some(session_id) = &event_session {
                            event["sessionId"] = json!(session_id);
                        }
                        if !cdp_send(&writer, &event) {
                            return;
                        }
                    }
                    None if announced => {
                        dialog_announced.insert(id.clone(), false);
                        let mut event = json!({
                            "method": "Page.javascriptDialogClosed",
                            "params": {"result": true, "userInput": ""},
                        });
                        if let Some(session_id) = &event_session {
                            event["sessionId"] = json!(session_id);
                        }
                        if !cdp_send(&writer, &event) {
                            return;
                        }
                    }
                    _ => {}
                }
            }
            // Fetch.requestPaused / authRequired events (5k).
            if let Some(intercept) = shared.intercept_state() {
                let events = {
                    let mut guard = intercept.lock().unwrap();
                    std::mem::take(&mut guard.cdp_paused_events)
                };
                for event in events {
                    let mut message = cdp_paused_event_json(&event);
                    if let Some(session_id) = &event_session {
                        message["sessionId"] = json!(session_id);
                    }
                    if !cdp_send(&writer, &message) {
                        return;
                    }
                }
            }
        }
        match crate::bidi::parse_frame_pub(&buffer) {
            Ok(Some((frame, consumed))) => {
                buffer.drain(..consumed);
                match frame {
                    crate::bidi::FramePub::Text(text) => {
                        let text = if let Some(rest) =
                            text.strip_prefix("\u{1}fragment\u{1}")
                        {
                            fragment.push_str(rest);
                            continue 'connection;
                        } else if !fragment.is_empty() {
                            let mut full = std::mem::take(&mut fragment);
                            full.push_str(&text);
                            full
                        } else {
                            text
                        };
                        let Ok(message) =
                            serde_json::from_str::<Value>(&text)
                        else {
                            continue 'connection;
                        };
                        let id =
                            message.get("id").cloned().unwrap_or(Value::Null);
                        let method = message
                            .get("method")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let params = message
                            .get("params")
                            .cloned()
                            .unwrap_or(json!({}));
                        let reply_session = message
                            .get("sessionId")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let reply = reply_session.as_deref();
                        // Scope for target announcements: a bound
                        // endpoint only ever sees its own session.
                        let scope = bound_session.as_deref();

                        // ---- Browser-level Target/Browser ----
                        // Served here, not by one session thread,
                        // on both endpoints (round 5m, H6).
                        if reply.is_none()
                            && method == "Target.getBrowserContexts"
                        {
                            let mut ids: Vec<String> = server
                                .cdp_browser_contexts
                                .lock()
                                .unwrap()
                                .iter()
                                .filter(|context| {
                                    Some(context.as_str())
                                        != bound_session.as_deref()
                                        && Some(context.as_str())
                                            != conn
                                                .default_session
                                                .as_deref()
                                        && server.session_exists(context)
                                })
                                .cloned()
                                .collect();
                            ids.sort();
                            if !cdp_send(
                                &writer,
                                &cdp_result(
                                    &id,
                                    None,
                                    json!({"browserContextIds": ids}),
                                ),
                            ) {
                                return;
                            }
                            continue 'connection;
                        }
                        if reply.is_none()
                            && method == "Target.createBrowserContext"
                        {
                            if params
                                .get("proxyBypassList")
                                .and_then(|v| v.as_str())
                                .is_some_and(|v| !v.is_empty())
                            {
                                if !cdp_send(
                                    &writer,
                                    &cdp_error(
                                        &id,
                                        None,
                                        -32000,
                                        "proxyBypassList is not \
                                         supported for browser \
                                         contexts",
                                    ),
                                ) {
                                    return;
                                }
                                continue 'connection;
                            }
                            // Zero-page context must survive
                            // until dispose (round 6a).
                            let mut options =
                                json!({"cdpBrowserContext": true});
                            if let Some(proxy) = params
                                .get("proxyServer")
                                .and_then(|v| v.as_str())
                                .filter(|v| !v.is_empty())
                            {
                                options["proxy"] = json!(proxy);
                            }
                            let body = json!({"capabilities": {
                                "alwaysMatch": {
                                    "rapidon:options": options,
                                }}});
                            let response = match server.create_session(
                                &body,
                                host.as_deref(),
                            ) {
                                Ok(created) => {
                                    let new_id = created["sessionId"]
                                        .as_str()
                                        .unwrap_or("")
                                        .to_string();
                                    // A fresh WebDriver session
                                    // starts with one about:blank
                                    // window; a CDP browser
                                    // context starts with none
                                    // (Chrome: pages() is empty
                                    // until newPage). Close the
                                    // initial window so no phantom
                                    // page target is announced;
                                    // the first createTarget in
                                    // this context opens a real
                                    // window (zero-window sessions
                                    // are handled in main.rs).
                                    let initial: Vec<String> =
                                        page_targets(
                                            &server,
                                            Some(&new_id),
                                            false,
                                        )
                                        .iter()
                                        .filter_map(|(_, _, info)| {
                                            info["targetId"]
                                                .as_str()
                                                .map(|s| s.to_string())
                                        })
                                        .collect();
                                    for handle in &initial {
                                        let _ = server
                                            .session_command(
                                                &new_id,
                                                Op::Cdp {
                                                    method:
                                                        "Target.closeTarget"
                                                            .to_string(),
                                                    params: json!({
                                                        "targetId": handle,
                                                    }),
                                                },
                                            );
                                    }
                                    server
                                        .cdp_browser_contexts
                                        .lock()
                                        .unwrap()
                                        .insert(new_id.clone());
                                    conn.created_sessions
                                        .push(new_id.clone());
                                    cdp_result(
                                        &id,
                                        None,
                                        json!({"browserContextId":
                                            new_id}),
                                    )
                                }
                                Err(e) => {
                                    cdp_error(&id, None, -32000, e.message)
                                }
                            };
                            if !cdp_send(&writer, &response) {
                                return;
                            }
                            continue 'connection;
                        }
                        if reply.is_none()
                            && method == "Target.disposeBrowserContext"
                        {
                            let context_id = params
                                .get("browserContextId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let response = if context_id.is_empty() {
                                cdp_error(
                                    &id,
                                    None,
                                    -32602,
                                    "browserContextId required",
                                )
                            } else if Some(context_id.as_str())
                                == bound_session.as_deref()
                                && !server
                                    .cdp_browser_contexts
                                    .lock()
                                    .unwrap()
                                    .contains(&context_id)
                            {
                                cdp_error(
                                    &id,
                                    None,
                                    -32000,
                                    "cannot dispose the browser \
                                     context bound to this connection",
                                )
                            } else if !server.session_exists(&context_id) {
                                cdp_error(
                                    &id,
                                    None,
                                    -32000,
                                    format!(
                                        "no such browser context \
                                         {context_id:?}"
                                    ),
                                )
                            } else {
                                // Announce its targets gone
                                // before the session dies.
                                let handles: Vec<String> =
                                    page_targets(
                                        &server,
                                        Some(&context_id),
                                        false,
                                    )
                                    .iter()
                                    .filter_map(|(_, _, info)| {
                                        info["targetId"]
                                            .as_str()
                                            .map(|s| s.to_string())
                                    })
                                    .collect();
                                for handle in &handles {
                                    if !announce_target_gone(
                                        &writer,
                                        &mut conn,
                                        handle,
                                    ) {
                                        return;
                                    }
                                }
                                match server.delete_session(&context_id) {
                                    Ok(_) => {
                                        if conn.default_session.as_deref()
                                            == Some(context_id.as_str())
                                        {
                                            conn.default_session = None;
                                        }
                                        conn.created_sessions
                                            .retain(|s| s != &context_id);
                                        cdp_result(&id, None, json!({}))
                                    }
                                    Err(e) => cdp_error(
                                        &id,
                                        None,
                                        -32000,
                                        e.message,
                                    ),
                                }
                            };
                            if !cdp_send(&writer, &response) {
                                return;
                            }
                            continue 'connection;
                        }
                        if reply.is_none()
                            && method == "Target.setDiscoverTargets"
                        {
                            conn.discover = params
                                .get("discover")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            conn.discover_filter = params
                                .get("filter")
                                .cloned()
                                .unwrap_or(Value::Null);
                            if conn.discover
                                && !announce_targets(
                                    &server,
                                    &writer,
                                    &mut conn,
                                    scope,
                                )
                            {
                                return;
                            }
                            if !cdp_send(
                                &writer,
                                &cdp_result(&id, None, json!({})),
                            ) {
                                return;
                            }
                            continue 'connection;
                        }
                        if method == "Target.setAutoAttach" {
                            let auto = params
                                .get("autoAttach")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let filter = params
                                .get("filter")
                                .cloned()
                                .unwrap_or(Value::Null);
                            match reply {
                                None => {
                                    conn.auto_attach = auto;
                                    conn.auto_attach_filter = filter;
                                    if auto
                                        && !announce_targets(
                                            &server,
                                            &writer,
                                            &mut conn,
                                            scope,
                                        )
                                    {
                                        return;
                                    }
                                }
                                Some(session_id)
                                    if session_id
                                        .starts_with("tab-") =>
                                {
                                    if auto {
                                        conn.tab_auto_attach.insert(
                                            session_id.to_string(),
                                            filter,
                                        );
                                        if !announce_targets(
                                            &server,
                                            &writer,
                                            &mut conn,
                                            scope,
                                        ) {
                                            return;
                                        }
                                    } else {
                                        conn.tab_auto_attach
                                            .remove(session_id);
                                    }
                                }
                                Some(_) => {
                                    // Page session: no child
                                    // targets to auto-attach.
                                }
                            }
                            if !cdp_send(
                                &writer,
                                &cdp_result(&id, reply, json!({})),
                            ) {
                                return;
                            }
                            continue 'connection;
                        }
                        if reply.is_none()
                            && method == "Target.createTarget"
                        {
                            let url = params
                                .get("url")
                                .and_then(|v| v.as_str())
                                .unwrap_or("about:blank")
                                .to_string();
                            let context_id = params
                                .get("browserContextId")
                                .and_then(|v| v.as_str())
                                .filter(|v| !v.is_empty())
                                .map(|v| v.to_string());
                            let target_session = match &context_id {
                                Some(context)
                                    if server.session_exists(context) =>
                                {
                                    Some(context.clone())
                                }
                                Some(_) => None,
                                None => match &conn.default_session {
                                    Some(existing)
                                        if server
                                            .session_exists(existing) =>
                                    {
                                        Some(existing.clone())
                                    }
                                    _ => match server.create_session(
                                        &json!({"capabilities":
                                            {"alwaysMatch": {
                                                "rapidon:options": {
                                                    "cdpBrowserContext":
                                                        true,
                                                }}}}),
                                        host.as_deref(),
                                    ) {
                                        Ok(created) => {
                                            let new_id =
                                                created["sessionId"]
                                                    .as_str()
                                                    .unwrap_or("")
                                                    .to_string();
                                            conn.default_session =
                                                Some(new_id.clone());
                                            conn.created_sessions
                                                .push(new_id.clone());
                                            if let Some(behavior) = conn
                                                .pending_download_behavior
                                                .take()
                                            {
                                                let _ = server
                                                    .session_command(
                                                        &new_id,
                                                        Op::Cdp {
                                                            method:
                                                                "Browser.setDownloadBehavior"
                                                                    .to_string(),
                                                            params: behavior,
                                                        },
                                                    );
                                            }
                                            Some(new_id)
                                        }
                                        Err(e) => {
                                            if !cdp_send(
                                                &writer,
                                                &cdp_error(
                                                    &id,
                                                    None,
                                                    -32000,
                                                    e.message,
                                                ),
                                            ) {
                                                return;
                                            }
                                            continue 'connection;
                                        }
                                    },
                                },
                            };
                            let Some(target_session) = target_session
                            else {
                                if !cdp_send(
                                    &writer,
                                    &cdp_error(
                                        &id,
                                        None,
                                        -32000,
                                        format!(
                                            "no such browser context \
                                             {:?}",
                                            context_id
                                                .unwrap_or_default()
                                        ),
                                    ),
                                ) {
                                    return;
                                }
                                continue 'connection;
                            };
                            // A fresh default session starts
                            // with one about:blank window;
                            // createTarget reuses it instead of
                            // leaving a stray first page, like
                            // a browser's initial tab. Only
                            // when this connection created the
                            // session and nothing was announced
                            // for it yet.
                            let reuse = context_id.is_none()
                                && bound_session.is_none()
                                && conn.created_sessions.last()
                                    == Some(&target_session);
                            let existing: Vec<String> = if reuse {
                                page_targets(
                                    &server,
                                    Some(&target_session),
                                    false,
                                )
                                .iter()
                                .filter_map(|(_, _, info)| {
                                    info["targetId"]
                                        .as_str()
                                        .map(|s| s.to_string())
                                })
                                .filter(|handle| {
                                    !conn.announced.contains(handle)
                                        && !conn.attached.contains(handle)
                                })
                                .collect()
                            } else {
                                Vec::new()
                            };
                            let created_handle = if existing.len() == 1 {
                                let handle = existing[0].clone();
                                if url != "about:blank" {
                                    let _ = server.session_command(
                                        &target_session,
                                        Op::SwitchWindow(handle.clone()),
                                    );
                                    match server.session_command(
                                        &target_session,
                                        Op::Navigate(url.clone()),
                                    ) {
                                        Ok(_) => Ok(handle),
                                        Err(e) => Err(e.message),
                                    }
                                } else {
                                    Ok(handle)
                                }
                            } else {
                                match server.session_command(
                                    &target_session,
                                    Op::Cdp {
                                        method: "Target.createTarget"
                                            .to_string(),
                                        params: json!({"url": url}),
                                    },
                                ) {
                                    Ok(envelope) => {
                                        if let Some(handle) = envelope
                                            .get("result")
                                            .and_then(|r| {
                                                r.get("targetId")
                                            })
                                            .and_then(|v| v.as_str())
                                        {
                                            Ok(handle.to_string())
                                        } else {
                                            Err(envelope
                                                .get("error")
                                                .and_then(|e| {
                                                    e.get("message")
                                                })
                                                .and_then(|v| v.as_str())
                                                .unwrap_or(
                                                    "createTarget failed",
                                                )
                                                .to_string())
                                        }
                                    }
                                    Err(e) => Err(e.message),
                                }
                            };
                            match created_handle {
                                Ok(handle) => {
                                    if !announce_targets(
                                        &server,
                                        &writer,
                                        &mut conn,
                                        scope,
                                    ) {
                                        return;
                                    }
                                    if !cdp_send(
                                        &writer,
                                        &cdp_result(
                                            &id,
                                            None,
                                            json!({"targetId": handle}),
                                        ),
                                    ) {
                                        return;
                                    }
                                }
                                Err(message) => {
                                    if !cdp_send(
                                        &writer,
                                        &cdp_error(
                                            &id, None, -32000, message,
                                        ),
                                    ) {
                                        return;
                                    }
                                }
                            }
                            continue 'connection;
                        }
                        if method == "Target.attachToTarget" {
                            let target_id = params
                                .get("targetId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let handle =
                                page_handle_of(&target_id).to_string();
                            let owner = session_from_target(&handle)
                                .filter(|sid| {
                                    server.session_exists(sid)
                                        && (scope.is_none()
                                            || scope == Some(sid.as_str()))
                                });
                            let response = match owner {
                                Some(owner) => {
                                    // Switch the session to the
                                    // target window; a missing
                                    // window is a closed target.
                                    match server.session_command(
                                        &owner,
                                        Op::SwitchWindow(handle.clone()),
                                    ) {
                                        Ok(_) => {
                                            let session_id = if conn
                                                .attached
                                                .contains(&target_id)
                                            {
                                                conn.manual_seq += 1;
                                                format!(
                                                    "{target_id}#manual-{}",
                                                    conn.manual_seq
                                                )
                                            } else {
                                                target_id.clone()
                                            };
                                            // Event before the
                                            // response: clients look
                                            // the session up as soon
                                            // as attach resolves.
                                            let infos = page_targets(
                                                &server,
                                                Some(&owner),
                                                conn.auto_attach_filter
                                                    .is_null()
                                                    && conn
                                                        .discover_filter
                                                        .is_null(),
                                            );
                                            let info = infos
                                                .iter()
                                                .find(|(_, _, info)| {
                                                    info["targetId"]
                                                        .as_str()
                                                        == Some(
                                                            handle.as_str(),
                                                        )
                                                })
                                                .map(|(_, index, info)| {
                                                    if target_id
                                                        .starts_with("tab-")
                                                    {
                                                        tab_info_of(
                                                            info, *index,
                                                        )
                                                    } else {
                                                        info.clone()
                                                    }
                                                })
                                                .unwrap_or_else(|| {
                                                    json!({
                                                        "targetId":
                                                            target_id,
                                                        "type": "page",
                                                        "title": "",
                                                        "url": "",
                                                        "attached": true,
                                                        "canAccessOpener":
                                                            true,
                                                    })
                                                });
                                            let mut event = json!({
                                                "method":
                                                    "Target.attachedToTarget",
                                                "params": {
                                                    "sessionId": session_id,
                                                    "targetInfo": info,
                                                    "waitingForDebugger":
                                                        false,
                                                },
                                            });
                                            if let Some(parent) = reply {
                                                event["sessionId"] =
                                                    json!(parent);
                                            }
                                            conn.attached
                                                .insert(session_id.clone());
                                            if !cdp_send(&writer, &event) {
                                                return;
                                            }
                                            cdp_result(
                                                &id,
                                                reply,
                                                json!({"sessionId":
                                                    session_id}),
                                            )
                                        }
                                        Err(_) => cdp_error(
                                            &id,
                                            reply,
                                            -32000,
                                            format!(
                                                "Target closed: no \
                                                 target {target_id:?}"
                                            ),
                                        ),
                                    }
                                }
                                None => cdp_error(
                                    &id,
                                    reply,
                                    -32000,
                                    format!(
                                        "no such target {target_id:?}"
                                    ),
                                ),
                            };
                            if !cdp_send(&writer, &response) {
                                return;
                            }
                            continue 'connection;
                        }
                        if method == "Target.detachFromTarget" {
                            let session_id = params
                                .get("sessionId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            if conn.attached.remove(&session_id) {
                                let base = session_id
                                    .split_once("#manual-")
                                    .map(|(base, _)| base)
                                    .unwrap_or(&session_id);
                                let mut event = json!({
                                    "method":
                                        "Target.detachedFromTarget",
                                    "params": {
                                        "sessionId": session_id,
                                        "targetId": base,
                                    },
                                });
                                if let Some(parent) = reply {
                                    event["sessionId"] = json!(parent);
                                }
                                if !cdp_send(&writer, &event) {
                                    return;
                                }
                            }
                            if !cdp_send(
                                &writer,
                                &cdp_result(&id, reply, json!({})),
                            ) {
                                return;
                            }
                            continue 'connection;
                        }
                        if reply.is_none()
                            && method == "Target.closeTarget"
                        {
                            let target_id = params
                                .get("targetId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let handle =
                                page_handle_of(&target_id).to_string();
                            let owner = session_from_target(&handle)
                                .filter(|sid| {
                                    server.session_exists(sid)
                                        && (scope.is_none()
                                            || scope == Some(sid.as_str()))
                                });
                            let success = match &owner {
                                Some(owner) => server
                                    .session_command(
                                        owner,
                                        Op::Cdp {
                                            method: "Target.closeTarget"
                                                .to_string(),
                                            params: json!({
                                                "targetId": handle,
                                            }),
                                        },
                                    )
                                    .ok()
                                    .and_then(|envelope| {
                                        envelope
                                            .get("result")
                                            .and_then(|r| {
                                                r.get("success")
                                            })
                                            .and_then(|v| v.as_bool())
                                    })
                                    .unwrap_or(false),
                                None => false,
                            };
                            if success
                                && !announce_target_gone(
                                    &writer,
                                    &mut conn,
                                    &handle,
                                )
                            {
                                return;
                            }
                            if !cdp_send(
                                &writer,
                                &cdp_result(
                                    &id,
                                    None,
                                    json!({"success": success}),
                                ),
                            ) {
                                return;
                            }
                            continue 'connection;
                        }
                        if reply.is_none()
                            && method == "Target.getTargets"
                            && bound_session.is_none()
                        {
                            let mut infos = Vec::new();
                            for (_sid, index, page_info) in
                                page_targets(
                                    &server,
                                    None,
                                    conn.auto_attach_filter.is_null()
                                        && conn
                                            .discover_filter
                                            .is_null(),
                                )
                            {
                                infos.push(tab_info_of(&page_info, index));
                                infos.push(page_info);
                            }
                            if !cdp_send(
                                &writer,
                                &cdp_result(
                                    &id,
                                    None,
                                    json!({"targetInfos": infos}),
                                ),
                            ) {
                                return;
                            }
                            continue 'connection;
                        }
                        if method == "Target.getTargetInfo"
                            && (reply.is_none()
                                || reply
                                    .is_some_and(|s| {
                                        s.starts_with("tab-")
                                    }))
                        {
                            let wanted = params
                                .get("targetId")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string())
                                .or_else(|| {
                                    reply.map(|s| s.to_string())
                                });
                            match wanted {
                                None => {
                                    // Browser target itself.
                                    if !cdp_send(
                                        &writer,
                                        &cdp_result(
                                            &id,
                                            None,
                                            json!({"targetInfo": {
                                                "targetId":
                                                    "rapidon-browser",
                                                "type": "browser",
                                                "title": "rapidon",
                                                "url": "",
                                                "attached": true,
                                                "canAccessOpener": false,
                                            }}),
                                        ),
                                    ) {
                                        return;
                                    }
                                    continue 'connection;
                                }
                                Some(target_id) => {
                                    let handle = page_handle_of(
                                        &target_id,
                                    )
                                    .to_string();
                                    if let Some(owner) =
                                        session_from_target(&handle)
                                            .filter(|sid| {
                                                server.session_exists(sid)
                                            })
                                    {
                                        let envelope = server
                                            .session_command(
                                                &owner,
                                                Op::Cdp {
                                                    method:
                                                        "Target.getTargetInfo"
                                                            .to_string(),
                                                    params: json!({
                                                        "targetId":
                                                            target_id,
                                                    }),
                                                },
                                            );
                                        let response = match envelope {
                                            Ok(envelope) => {
                                                let mut response =
                                                    json!({"id": id});
                                                if let Some(result) =
                                                    envelope.get("result")
                                                {
                                                        response["result"] =
                                                            result.clone();
                                                    }
                                                if let Some(error) =
                                                    envelope.get("error")
                                                {
                                                    response["error"] =
                                                        error.clone();
                                                }
                                                if let Some(session_id) =
                                                    reply
                                                {
                                                    response["sessionId"] =
                                                        json!(session_id);
                                                }
                                                response
                                            }
                                            Err(e) => cdp_error(
                                                &id,
                                                reply,
                                                -32000,
                                                e.message,
                                            ),
                                        };
                                        if !cdp_send(&writer, &response) {
                                            return;
                                        }
                                        continue 'connection;
                                    }
                                    if !cdp_send(
                                        &writer,
                                        &cdp_error(
                                            &id,
                                            reply,
                                            -32000,
                                            format!(
                                                "no target \
                                                 {target_id:?}"
                                            ),
                                        ),
                                    ) {
                                        return;
                                    }
                                    continue 'connection;
                                }
                            }
                        }
                        if reply.is_none()
                            && method == "Target.activateTarget"
                        {
                            let target_id = params
                                .get("targetId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let handle =
                                page_handle_of(&target_id).to_string();
                            let owner = session_from_target(&handle)
                                .filter(|sid| {
                                    server.session_exists(sid)
                                });
                            let response = match owner {
                                Some(owner) => match server
                                    .session_command(
                                        &owner,
                                        Op::SwitchWindow(handle),
                                    ) {
                                    Ok(_) => {
                                        cdp_result(&id, None, json!({}))
                                    }
                                    Err(_) => cdp_error(
                                        &id,
                                        None,
                                        -32000,
                                        format!(
                                            "no target {target_id:?}"
                                        ),
                                    ),
                                },
                                None => cdp_error(
                                    &id,
                                    None,
                                    -32000,
                                    format!("no target {target_id:?}"),
                                ),
                            };
                            if !cdp_send(&writer, &response) {
                                return;
                            }
                            continue 'connection;
                        }
                        if reply.is_none() && method == "Browser.close" {
                            // Close what this connection opened;
                            // a pre-existing bound WebDriver
                            // session is the owner's, not ours
                            // to kill (declared deviation from
                            // Chrome, where close kills the
                            // whole browser).
                            let created =
                                std::mem::take(&mut conn.created_sessions);
                            for session_id in &created {
                                let _ =
                                    server.delete_session(session_id);
                            }
                            let _ = cdp_send(
                                &writer,
                                &cdp_result(&id, None, json!({})),
                            );
                            return;
                        }
                        if reply.is_none()
                            && method == "Browser.setDownloadBehavior"
                        {
                            let context_id = params
                                .get("browserContextId")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let target = context_id
                                .filter(|sid| server.session_exists(sid))
                                .or_else(|| {
                                    conn.default_session
                                        .clone()
                                        .filter(|sid| {
                                            server.session_exists(sid)
                                        })
                                });
                            let response = match target {
                                Some(session_id) => match server
                                    .session_command(
                                        &session_id,
                                        Op::Cdp {
                                            method: method.clone(),
                                            params: params.clone(),
                                        },
                                    ) {
                                    Ok(envelope) => {
                                        let mut response =
                                            json!({"id": id});
                                        if let Some(result) =
                                            envelope.get("result")
                                        {
                                            response["result"] =
                                                result.clone();
                                        }
                                        if let Some(error) =
                                            envelope.get("error")
                                        {
                                            response["error"] =
                                                error.clone();
                                        }
                                        response
                                    }
                                    Err(e) => {
                                        cdp_error(&id, None, -32000, e.message)
                                    }
                                },
                                None => {
                                    conn.pending_download_behavior =
                                        Some(params.clone());
                                    cdp_result(&id, None, json!({}))
                                }
                            };
                            if !cdp_send(&writer, &response) {
                                return;
                            }
                            continue 'connection;
                        }
                        if reply.is_none()
                            && method == "Browser.getVersion"
                            && conn
                                .default_session
                                .as_deref()
                                .is_none_or(|sid| {
                                    !server.session_exists(sid)
                                })
                        {
                            if !cdp_send(
                                &writer,
                                &cdp_result(
                                    &id,
                                    None,
                                    json!({
                                        "protocolVersion": "1.3",
                                        "product":
                                            format!("rapidon/{VERSION}"),
                                        "revision": "rapidon",
                                        "userAgent": "rapidon-driver",
                                        "jsVersion": "obscura",
                                    }),
                                ),
                            ) {
                                return;
                            }
                            continue 'connection;
                        }

                        // ---- Page/session routing ----
                        // Route by CDP sessionId when present
                        // (flatten attach): it names the window
                        // whose page must run the command.
                        let parsed = reply.and_then(parse_cdp_session_id);
                        let (target_session, switch_handle) = match &parsed
                        {
                            Some((owner, handle, _is_tab))
                                if server.session_exists(owner) =>
                            {
                                (Some(owner.clone()), Some(handle.clone()))
                            }
                            _ => (
                                bound_session
                                    .clone()
                                    .or_else(|| {
                                        conn.default_session.clone()
                                    })
                                    .filter(|sid| {
                                        server.session_exists(sid)
                                    }),
                                None,
                            ),
                        };
                        let Some(target_session) = target_session else {
                            if !cdp_send(
                                &writer,
                                &cdp_error(
                                    &id,
                                    reply,
                                    -32601,
                                    format!(
                                        "'{method}' wasn't found (no \
                                         target; Target.createTarget \
                                         first)"
                                    ),
                                ),
                            ) {
                                return;
                            }
                            continue 'connection;
                        };
                        // Fetch resolutions are served off the
                        // session thread (it is blocked inside
                        // the paused request), like BiDi
                        // continue* (round 5k).
                        if matches!(
                            method.as_str(),
                            "Fetch.continueRequest"
                                | "Fetch.fulfillRequest"
                                | "Fetch.failRequest"
                                | "Fetch.continueResponse"
                                | "Fetch.continueWithAuth"
                        ) {
                            let response = resolve_cdp_fetch(
                                &server,
                                &target_session,
                                &method,
                                &params,
                                &id,
                                reply,
                            );
                            if !cdp_send(&writer, &response) {
                                return;
                            }
                            continue 'connection;
                        }
                        // Blocking commands (navigation,
                        // evaluate) run on their own thread:
                        // the connection loop must keep reading
                        // Fetch.continue* and pushing
                        // Fetch.requestPaused while they run
                        // (round 5k).
                        const CDP_BLOCKING: &[&str] = &[
                            "Page.navigate",
                            "Page.reload",
                            "Runtime.evaluate",
                            "Runtime.callFunctionOn",
                        ];
                        if CDP_BLOCKING.contains(&method.as_str()) {
                            let server = server.clone();
                            let writer = writer.clone();
                            let discover = conn.discover;
                            std::thread::spawn(move || {
                                let _ = cdp_command_and_respond(
                                    server,
                                    target_session,
                                    switch_handle,
                                    method,
                                    params,
                                    id,
                                    reply_session,
                                    discover,
                                    writer,
                                );
                            });
                        } else if cdp_command_and_respond(
                            server.clone(),
                            target_session,
                            switch_handle,
                            method,
                            params,
                            id,
                            reply_session,
                            conn.discover,
                            writer.clone(),
                        )
                        .is_err()
                        {
                            return;
                        }
                    }
                    crate::bidi::FramePub::Ping(payload) => {
                        if crate::bidi::write_frame_pub(
                            &mut writer.lock().unwrap(),
                            0xA,
                            &payload,
                        )
                        .is_err()
                        {
                            return;
                        }
                    }
                    crate::bidi::FramePub::Pong => {}
                    crate::bidi::FramePub::Close => return,
                }
            }
            Ok(None) => {
                let mut chunk = [0u8; 16384];
                match stream.read(&mut chunk) {
                    Ok(0) => return,
                    Ok(n) => buffer.extend_from_slice(&chunk[..n]),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind()
                                == std::io::ErrorKind::TimedOut =>
                    {
                        // (placeholder, fixed below)
                    }
                    Err(_) => return,
                }
            }
            Err(_) => return,
        }
    }
}

/// Build the Fetch.requestPaused / Fetch.authRequired event for
/// one paused request (round 5k).
fn cdp_paused_event_json(
    event: &rapidon_engine::CdpPausedEvent,
) -> Value {
    let headers: serde_json::Map<String, Value> = event
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), json!(value)))
        .collect();
    if event.phase == "authRequired" {
        let challenge = event.challenge.clone().unwrap_or_default();
        let scheme = challenge
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let realm = challenge
            .split(',')
            .find_map(|part| {
                let (key, value) = part.trim().split_once('=')?;
                key.trim()
                    .eq_ignore_ascii_case("realm")
                    .then(|| value.trim().trim_matches('"').to_string())
            })
            .unwrap_or_default();
        return json!({
            "method": "Fetch.authRequired",
            "params": {
                "requestId": event.request_id,
                "request": {
                    "url": event.url,
                    "method": event.method,
                    "headers": headers,
                    "initialPriority": "High",
                    "referrerPolicy": "unsafe-url",
                },
                "frameId": "",
                "resourceType": event.resource_type,
                "authChallenge": {
                    "source": "Server",
                    "origin": crate::origin_of(&event.url),
                    "scheme": scheme,
                    "realm": realm,
                },
            },
        });
    }
    let mut params = json!({
        "requestId": event.request_id,
        "request": {
            "url": event.url,
            "method": event.method,
            "headers": headers,
            "initialPriority": "High",
            "referrerPolicy": "unsafe-url",
        },
        "frameId": "",
        "resourceType": event.resource_type,
    });
    if let Some(body) = &event.body {
        if !body.is_empty() {
            params["request"]["postData"] =
                json!(String::from_utf8_lossy(body));
            params["request"]["hasPostData"] = json!(true);
        }
    }
    if event.phase == "responseStarted" {
        params["responseStatusCode"] =
            json!(event.response_status.unwrap_or(0));
        params["responseHeaders"] = json!(event
            .response_headers
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect::<Vec<_>>());
    }
    json!({"method": "Fetch.requestPaused", "params": params})
}

/// Resolve one CDP Fetch paused request off the session thread
/// (round 5k). Returns the CDP response envelope.
fn resolve_cdp_fetch(
    server: &Arc<Server>,
    session_id: &str,
    method: &str,
    params: &Value,
    id: &Value,
    reply_session: Option<&str>,
) -> Value {
    use rapidon_engine::InterceptResolution;
    let request_id = params
        .get("requestId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let shared = server
        .shared_sessions
        .lock()
        .unwrap()
        .get(session_id)
        .cloned();
    let paused = shared
        .as_ref()
        .and_then(|shared| shared.intercept_state())
        .and_then(|intercept| {
            intercept.lock().unwrap().bidi_paused.remove(&request_id)
        });
    let Some(paused) = paused else {
        let mut response = json!({
            "id": id,
            "error": {"code": -32000,
                      "message": format!(
                          "no such paused Fetch request {request_id:?}")},
        });
        if let Some(session_id) = reply_session {
            response["sessionId"] = json!(session_id);
        }
        return response;
    };
    let header_map = |value: Option<&Value>| {
        value.and_then(|v| v.as_array()).map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some((
                        item.get("name")?.as_str()?.to_string(),
                        item.get("value")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    ))
                })
                .collect::<std::collections::HashMap<String, String>>()
        })
    };
    let resolution = match method {
        "Fetch.continueRequest" => InterceptResolution::Continue {
            url: params
                .get("url")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            method: params
                .get("method")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            headers: header_map(params.get("headers")),
            body: params
                .get("postData")
                .and_then(|v| v.as_str())
                .and_then(|text| {
                    base64::engine::general_purpose::STANDARD
                        .decode(text)
                        .ok()
                }),
        },
        "Fetch.fulfillRequest" => {
            let body = params
                .get("body")
                .and_then(|v| v.as_str())
                .and_then(|text| {
                    base64::engine::general_purpose::STANDARD
                        .decode(text)
                        .ok()
                })
                .unwrap_or_default();
            InterceptResolution::Fulfill {
                status: params
                    .get("responseCode")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(200) as u16,
                headers: header_map(params.get("responseHeaders"))
                    .unwrap_or_default(),
                body: String::from_utf8_lossy(&body).into_owned(),
                body_base64: base64::engine::general_purpose::STANDARD
                    .encode(&body),
            }
        }
        "Fetch.failRequest" => InterceptResolution::Fail {
            reason: params
                .get("errorReason")
                .and_then(|v| v.as_str())
                .unwrap_or("Aborted")
                .to_string(),
        },
        "Fetch.continueResponse" => {
            InterceptResolution::ContinueResponse {
                status: params
                    .get("responseCode")
                    .and_then(|v| v.as_u64())
                    .map(|code| code as u16),
                headers: header_map(params.get("responseHeaders")),
            }
        }
        "Fetch.continueWithAuth" => {
            let challenge = params.get("authChallengeResponse");
            match challenge
                .and_then(|c| c.get("response"))
                .and_then(|v| v.as_str())
            {
                Some("ProvideCredentials") => {
                    InterceptResolution::ContinueWithAuth {
                        username: challenge
                            .and_then(|c| c.get("username"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        password: challenge
                            .and_then(|c| c.get("password"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    }
                }
                _ => InterceptResolution::CancelAuth,
            }
        }
        _ => unreachable!(),
    };
    let _ = paused.resolver.send(resolution);
    let mut response = json!({"id": id, "result": {}});
    if let Some(session_id) = reply_session {
        response["sessionId"] = json!(session_id);
    }
    response
}


/// Run one routed CDP command on the session and write the
/// response plus synthesized lifecycle/network events
/// (round 5k extraction: blocking commands run this on
/// their own thread so Fetch.requestPaused can be answered
/// while a navigation is in flight).
fn cdp_command_and_respond(
    server: Arc<Server>,
    target_session: String,
    switch_handle: Option<String>,
    method: String,
    params: Value,
    id: Value,
    reply_session: Option<String>,
    discover: bool,
    writer: Arc<std::sync::Mutex<TcpStream>>,
) -> std::io::Result<()> {
// A CDP session id names its window: make it the session's
// current window first, inside this thread, so commands for
// two pages of one session cannot cross (round 5m).
if let Some(handle) = &switch_handle {
    if server
        .session_command(
            &target_session,
            Op::SwitchWindow(handle.clone()),
        )
        .is_err()
    {
        let mut response = json!({
            "id": id,
            "error": {"code": -32000,
                      "message": format!(
                          "Target closed: no window {handle:?}")},
        });
        if let Some(session_id) = &reply_session {
            response["sessionId"] = json!(session_id);
        }
        if crate::bidi::write_json_pub(
            &mut writer.lock().unwrap(),
            &response,
        )
        .is_err()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "cdp write failed",
            ));
        }
        return Ok(());
    }
}
let envelope = server.session_command(
    &target_session,
    Op::Cdp {
        method: method.clone(),
        params: params.clone(),
    },
);
let mut queued_events: Vec<Value> = Vec::new();
let mut nav_internal = json!({});
let mut response = match envelope {
    Ok(value) => {
        if let Some(events) = value
            .get("_rapidonEvents")
            .and_then(|v| v.as_array())
        {
            queued_events = events.clone();
        }
        let mut response = json!({"id": id});
        if let Some(result) = value.get("result") {
            let mut result = result.clone();
            if let Some(map) = result.as_object_mut() {
                for key in [
                    "_rapidonStatus",
                    "_rapidonHeaders",
                    "_rapidonMimeType",
                    "_rapidonFinalUrl",
                    "_rapidonTitle",
                ] {
                    if let Some(internal) = map.remove(key) {
                        nav_internal[key] = internal;
                    }
                }
            }
            response["result"] = result;
        }
        if let Some(error) = value.get("error") {
            response["error"] = error.clone();
        }
        response
    }
    Err(e) => json!({
        "id": id,
        "error": {"code": -32000, "message": e.message},
    }),
};
if let Some(session_id) = &reply_session {
    response["sessionId"] = json!(session_id);
}
if crate::bidi::write_json_pub(&mut writer.lock().unwrap(), &response)
    .is_err()
{
    return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "cdp write failed",
            ));
}
for mut event in queued_events {
    if let Some(session_id) = &reply_session {
        event["sessionId"] = json!(session_id);
    }
    if crate::bidi::write_json_pub(&mut writer.lock().unwrap(), &event)
        .is_err()
    {
        return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "cdp write failed",
            ));
    }
}
// Lifecycle events Playwright/Puppeteer
// wait on after navigation.
if (method == "Page.navigate"
    || method == "Page.reload")
    && response
        .get("result")
        .map(|r| r.get("errorText").is_none())
        .unwrap_or(false)
{
    let frame_id = response
        .get("result")
        .and_then(|r| r.get("frameId"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let url = nav_internal
        .get("_rapidonFinalUrl")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            params
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        });
    let status = nav_internal
        .get("_rapidonStatus")
        .and_then(|v| v.as_u64())
        .unwrap_or(200);
    let headers = nav_internal
        .get("_rapidonHeaders")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mime_type = nav_internal
        .get("_rapidonMimeType")
        .and_then(|v| v.as_str())
        .unwrap_or("text/html")
        .to_string();
    let title = nav_internal
        .get("_rapidonTitle")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // CDP timestamps are monotonic seconds,
    // not unix time.
    let timestamp = std::fs::read_to_string(
        "/proc/uptime",
    )
    .ok()
    .and_then(|text| {
        text.split_whitespace()
            .next()
            .and_then(|v| v.parse::<f64>().ok())
    })
    .unwrap_or(0.0);
    let loader_id = response
        .get("result")
        .and_then(|r| r.get("loaderId"))
        .and_then(|v| v.as_str())
        .unwrap_or(&frame_id)
        .to_string();
    let lifecycle = |name: &str| {
        json!({
            "method": "Page.lifecycleEvent",
            "params": {
                "frameId": frame_id,
                "loaderId": loader_id,
                "name": name,
                "timestamp": timestamp,
            },
        })
    };
    let wall_time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let events = vec![
        json!({"method":
            "Network.requestWillBeSent",
            "params": {
                "requestId": loader_id,
                "loaderId": loader_id,
                "documentURL": url,
                "request": {
                    "url": url, "method": "GET",
                    "headers": {},
                    "initialPriority": "VeryHigh",
                    "referrerPolicy": "unsafe-url",
                },
                "timestamp": timestamp,
                "wallTime": wall_time,
                "initiator": {"type": "other"},
                "redirectHasExtraInfo": false,
                "type": "Document",
                "frameId": frame_id,
                "hasUserGesture": false,
            }}),
        json!({"method": "Page.frameStartedLoading",
            "params": {"frameId": frame_id}}),
        json!({"method": "Page.frameNavigated",
            "params": {"frame": {
                "id": frame_id,
                "loaderId": loader_id,
                "url": url,
                "domainAndRegistry": "",
                "securityOrigin": crate::origin_of(&url),
                "mimeType": "text/html",
                "secureContextType": "Secure",
                "crossOriginIsolatedContextType":
                    "NotIsolated",
                "gatedAPIFeatures": [],
            }}}),
        lifecycle("init"),
        lifecycle("DOMContentLoaded"),
        json!({"method":
            "Page.domContentEventFired",
            "params": {"timestamp": timestamp}}),
        lifecycle("load"),
        json!({"method": "Page.loadEventFired",
            "params": {"timestamp": timestamp}}),
        lifecycle("networkIdle"),
        json!({"method": "Network.responseReceived",
            "params": {
                "requestId": loader_id,
                "loaderId": loader_id,
                "timestamp": timestamp,
                "type": "Document",
                "response": {
                    "url": url, "status": status,
                    "statusText": "",
                    "headers": headers,
                    "mimeType": mime_type,
                    "connectionReused": false,
                    "connectionId": 1,
                    "encodedDataLength": 0,
                    "securityState": "neutral",
                },
                "hasExtraInfo": false,
                "frameId": frame_id,
            }}),
        json!({"method": "Network.loadingFinished",
            "params": {
                "requestId": loader_id,
                "timestamp": timestamp,
                "encodedDataLength": 0,
            }}),
        json!({"method": "Page.frameStoppedLoading",
            "params": {"frameId": frame_id}}),
    ];
    for mut event in events {
        if let Some(session_id) = &reply_session {
            event["sessionId"] = json!(session_id);
        }
        if crate::bidi::write_json_pub(
            &mut writer.lock().unwrap(),
            &event,
        )
        .is_err()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "cdp write failed",
            ));
        }
    }
    // Target url/title changed (round 5m): browser-level
    // event, no sessionId, for discover clients.
    if discover && !frame_id.is_empty() {
        for (target_id, kind) in [
            (frame_id.clone(), "page"),
            (format!("tab-{frame_id}"), "tab"),
        ] {
            let event = json!({
                "method": "Target.targetInfoChanged",
                "params": {"targetInfo": {
                    "targetId": target_id,
                    "type": kind,
                    "title": title,
                    "url": url,
                    "attached": true,
                    "canAccessOpener": true,
                }},
            });
            if crate::bidi::write_json_pub(
                &mut writer.lock().unwrap(),
                &event,
            )
            .is_err()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "cdp write failed",
                ));
            }
        }
    }
    }
    Ok(())
}
