//! rapidon-http — RAPIDON's headless HTTP/capture CLI.
//!
//! The Termux/Android variant of RAPIDON: the real `rapidon-network`
//! client (reqwest + rustls/ring: HTTP/1.1, HTTP/2, gzip/brotli/
//! deflate, cookies, redirects, HTTP/HTTPS-CONNECT/SOCKS5 proxies
//! with no silent direct fallback) wired to the real
//! `rapidon-capture` store, so every request can be exported as
//! HAR 1.2. No browser engine, no JS, no WebDriver in this binary —
//! that is the honest scope of the Android build while the V8
//! engine has no Android prebuilt (see docs/ANDROID.md).
//!
//! Usage: rapidon-http [options] <url> [url...]
//! Multiple URLs run sequentially on one client: cookies and the
//! connection pool are shared, and one HAR file covers all of them.

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rapidon_capture::{client_with_capture, CaptureConfig, CaptureStore};
use rapidon_network::{ClientConfig, Method, MultipartForm, ProxyConfig};

const VERSION: &str = concat!("rapidon-http ", env!("CARGO_PKG_VERSION"));

const HELP: &str = "\
rapidon-http — RAPIDON headless HTTP client + capture (HAR) CLI
No browser/JS/WebDriver: this is the HTTP/capture layer only.

USAGE:
    rapidon-http [options] <url> [url...]

REQUEST:
    -X, --request <METHOD>   HTTP method (default: GET, or POST with a body)
    -H, --header 'K: V'      add a header (repeatable)
    -d, --data <data|@file>  request body (sets POST unless -X given)
        --data-binary <@file|@->  raw body from file/stdin
        --json <json|@file>  JSON body, Content-Type: application/json
    -F, --form 'name=value'  multipart field (repeatable)
    -F, --form 'name=@file'  multipart file part
    -A, --user-agent <ua>    User-Agent header
        --query 'k=v'        add a query parameter (repeatable)
    -I, --head               HEAD request, print response headers
    -i, --include            print response headers before the body

CONNECTION:
        --proxy <url>        http://, https://, socks5://, socks5h://
                             (auth in URL; failure is an error, never a
                             silent direct fallback)
        --timeout <secs>     total request timeout (default 30)
        --connect-timeout <secs>  connect timeout (default 10)
        --max-redirs <n>     redirect limit (0 = do not follow)
        --cacert <file.pem>  extra root CA to trust (verification stays on)
        --no-compression     disable gzip/brotli/deflate decoding
        --repeat <n>         run the URL list n times (shared cookies/pool)

COOKIES:
    -b, --cookie 'a=b; c=d'  send cookies (repeatable)
    -c, --cookie-jar <file>  load cookies before, save Set-Cookie after
                             (Netscape/curl jar format)

CAPTURE / OUTPUT:
        --har <file>         write HAR 1.2 of every request to <file>
    -o, --output <file>      write body to file instead of stdout
                             (with several URLs: last body wins; use
                             --output-dir for one file per URL)
        --output-dir <dir>   write each body to <dir>/0001, 0002, ...
    -s, --silent             no per-request status line on stderr
        --fail               exit 22 if any response status >= 400
    -h, --help               this help
    -V, --version            version

ENVIRONMENT (flags override):
    RAPIDON_PROXY, RAPIDON_TIMEOUT, RAPIDON_USER_AGENT,
    RAPIDON_HAR, RAPIDON_COOKIE_JAR

EXIT CODES: 0 ok · 1 request/IO error · 2 usage error · 22 --fail status
";

#[derive(Default)]
struct Opts {
    method: Option<String>,
    headers: Vec<(String, String)>,
    query: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    content_type: Option<String>,
    form: Vec<(String, FormPart)>,
    user_agent: Option<String>,
    head: bool,
    include: bool,
    proxy: Option<String>,
    timeout: Option<f64>,
    connect_timeout: Option<f64>,
    max_redirs: Option<usize>,
    cacert: Option<String>,
    no_compression: bool,
    repeat: usize,
    cookies: Vec<String>,
    cookie_jar: Option<String>,
    har: Option<String>,
    output: Option<String>,
    output_dir: Option<String>,
    silent: bool,
    fail: bool,
    urls: Vec<String>,
}

enum FormPart {
    Text(String),
    File(String),
}

fn env_or(flag: Option<String>, var: &str) -> Option<String> {
    flag.or_else(|| std::env::var(var).ok().filter(|v| !v.is_empty()))
}

fn read_data_arg(arg: &str) -> Result<Vec<u8>, String> {
    if let Some(path) = arg.strip_prefix('@') {
        if path == "-" {
            let mut buf = Vec::new();
            std::io::stdin()
                .read_to_end(&mut buf)
                .map_err(|e| format!("reading stdin: {e}"))?;
            Ok(buf)
        } else {
            std::fs::read(path).map_err(|e| format!("reading {path}: {e}"))
        }
    } else {
        Ok(arg.as_bytes().to_vec())
    }
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        repeat: 1,
        ..Default::default()
    };
    let mut i = 0;
    let mut only_urls = false;
    while i < args.len() {
        let a = &args[i];
        let mut next = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        if only_urls || !a.starts_with('-') || a == "-" {
            o.urls.push(a.clone());
        } else {
            // Support --flag=value for long flags.
            let (flag, inline_val): (&str, Option<String>) = match a.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
                _ => (a.as_str(), None),
            };
            macro_rules! val {
                ($name:expr) => {
                    match inline_val.clone() {
                        Some(v) => v,
                        None => next($name)?,
                    }
                };
            }
            match flag {
                "--" => only_urls = true,
                "-h" | "--help" => {
                    print!("{HELP}");
                    std::process::exit(0);
                }
                "-V" | "--version" => {
                    println!("{VERSION}");
                    std::process::exit(0);
                }
                "-X" | "--request" => o.method = Some(val!("--request")),
                "-H" | "--header" => {
                    let h = val!("--header");
                    let (k, v) = h
                        .split_once(':')
                        .ok_or_else(|| format!("bad header (want 'K: V'): {h}"))?;
                    o.headers.push((k.trim().to_string(), v.trim().to_string()));
                }
                "--query" => {
                    let q = val!("--query");
                    let (k, v) = q.split_once('=').unwrap_or((q.as_str(), ""));
                    o.query.push((k.to_string(), v.to_string()));
                }
                "-d" | "--data" | "--data-binary" => {
                    o.body = Some(read_data_arg(&val!("--data"))?);
                }
                "--json" => {
                    o.body = Some(read_data_arg(&val!("--json"))?);
                    o.content_type = Some("application/json".to_string());
                }
                "-F" | "--form" => {
                    let f = val!("--form");
                    let (name, value) = f
                        .split_once('=')
                        .ok_or_else(|| format!("bad form field (want name=value): {f}"))?;
                    if let Some(path) = value.strip_prefix('@') {
                        o.form.push((name.to_string(), FormPart::File(path.to_string())));
                    } else {
                        o.form.push((name.to_string(), FormPart::Text(value.to_string())));
                    }
                }
                "-A" | "--user-agent" => o.user_agent = Some(val!("--user-agent")),
                "-I" | "--head" => o.head = true,
                "-i" | "--include" => o.include = true,
                "--proxy" => o.proxy = Some(val!("--proxy")),
                "--timeout" => {
                    o.timeout = Some(
                        val!("--timeout")
                            .parse()
                            .map_err(|_| "--timeout wants seconds (number)".to_string())?,
                    )
                }
                "--connect-timeout" => {
                    o.connect_timeout = Some(
                        val!("--connect-timeout")
                            .parse()
                            .map_err(|_| "--connect-timeout wants seconds".to_string())?,
                    )
                }
                "--max-redirs" => {
                    o.max_redirs = Some(
                        val!("--max-redirs")
                            .parse()
                            .map_err(|_| "--max-redirs wants a count".to_string())?,
                    )
                }
                "--cacert" => o.cacert = Some(val!("--cacert")),
                "--no-compression" => o.no_compression = true,
                "--repeat" => {
                    o.repeat = val!("--repeat")
                        .parse()
                        .map_err(|_| "--repeat wants a count".to_string())?;
                    if o.repeat == 0 {
                        return Err("--repeat must be >= 1".to_string());
                    }
                }
                "-b" | "--cookie" => o.cookies.push(val!("--cookie")),
                "-c" | "--cookie-jar" => o.cookie_jar = Some(val!("--cookie-jar")),
                "--har" => o.har = Some(val!("--har")),
                "-o" | "--output" => o.output = Some(val!("--output")),
                "--output-dir" => o.output_dir = Some(val!("--output-dir")),
                "-s" | "--silent" => o.silent = true,
                "--fail" => o.fail = true,
                other => return Err(format!("unknown option: {other} (see --help)")),
            }
        }
        i += 1;
    }
    o.proxy = env_or(o.proxy, "RAPIDON_PROXY");
    o.user_agent = env_or(o.user_agent, "RAPIDON_USER_AGENT");
    o.har = env_or(o.har, "RAPIDON_HAR");
    o.cookie_jar = env_or(o.cookie_jar, "RAPIDON_COOKIE_JAR");
    if o.timeout.is_none() {
        if let Ok(v) = std::env::var("RAPIDON_TIMEOUT") {
            o.timeout = v.parse().ok();
        }
    }
    if o.urls.is_empty() {
        return Err("no URL given (see --help)".to_string());
    }
    Ok(o)
}

/// One Netscape jar line: domain, flag, path, secure, expiry, name, value.
struct JarCookie {
    domain: String,
    path: String,
    secure: bool,
    name: String,
    value: String,
}

fn load_jar(path: &str) -> Vec<JarCookie> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 7 {
                return None;
            }
            Some(JarCookie {
                domain: f[0].trim_start_matches('.').to_string(),
                path: f[2].to_string(),
                secure: f[3].eq_ignore_ascii_case("TRUE"),
                name: f[5].to_string(),
                value: f[6].to_string(),
            })
        })
        .collect()
}

fn save_jar(path: &str, cookies: &[JarCookie]) -> Result<(), String> {
    let mut out = String::from("# Netscape HTTP Cookie File\n# Written by rapidon-http\n");
    for c in cookies {
        out.push_str(&format!(
            "{}\tFALSE\t{}\t{}\t0\t{}\t{}\n",
            c.domain,
            if c.path.is_empty() { "/" } else { &c.path },
            if c.secure { "TRUE" } else { "FALSE" },
            c.name,
            c.value
        ));
    }
    std::fs::write(path, out).map_err(|e| format!("writing cookie jar {path}: {e}"))
}

fn host_of(url: &str) -> String {
    rapidon_network::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_default()
}

async fn run(opts: Opts) -> i32 {
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let mut config = ClientConfig::default();
    if let Some(secs) = opts.timeout {
        config.timeout = Some(Duration::from_secs_f64(secs.max(0.0)));
    }
    if let Some(secs) = opts.connect_timeout {
        config.connect_timeout = Some(Duration::from_secs_f64(secs.max(0.0)));
    }
    if let Some(n) = opts.max_redirs {
        config.redirect_limit = Some(n);
    }
    if let Some(ua) = &opts.user_agent {
        config.user_agent = Some(ua.clone());
    }
    if opts.no_compression {
        config.compression = false;
    }
    if let Some(proxy_url) = &opts.proxy {
        match ProxyConfig::new(proxy_url.clone()) {
            Ok(p) => config.proxy = Some(p),
            Err(e) => {
                eprintln!("rapidon-http: bad proxy: {e}");
                return 2;
            }
        }
    }
    if let Some(pem_path) = &opts.cacert {
        match std::fs::read(pem_path) {
            Ok(pem) => config.root_certificates_pem.push(pem),
            Err(e) => {
                eprintln!("rapidon-http: reading --cacert {pem_path}: {e}");
                return 2;
            }
        }
    }
    let client = match client_with_capture(config, store.clone()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rapidon-http: client error: {e}");
            return 1;
        }
    };

    let mut jar: Vec<JarCookie> = opts
        .cookie_jar
        .as_deref()
        .map(load_jar)
        .unwrap_or_default();
    if let Some(dir) = &opts.output_dir {
        if let Err(e) = std::fs::create_dir_all(dir) {
            eprintln!("rapidon-http: creating {dir}: {e}");
            return 1;
        }
    }

    let method_name = opts.method.clone().unwrap_or_else(|| {
        if opts.head {
            "HEAD".to_string()
        } else if opts.body.is_some() || !opts.form.is_empty() {
            "POST".to_string()
        } else {
            "GET".to_string()
        }
    });
    let method = match Method::from_bytes(method_name.to_ascii_uppercase().as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            eprintln!("rapidon-http: bad method: {method_name}");
            return 2;
        }
    };

    let mut exit = 0;
    let mut seq = 0usize;
    for _round in 0..opts.repeat {
        for url in &opts.urls {
            seq += 1;
            // Seed jar + --cookie cookies for this URL's host. The
            // client's own jar then carries them (and any Set-Cookie)
            // across the whole run.
            let host = host_of(url);
            for c in &jar {
                if host == c.domain || host.ends_with(&format!(".{}", c.domain)) {
                    let _ = client.set_cookie(url, &format!("{}={}; Path={}", c.name, c.value, c.path));
                }
            }
            for cookie in &opts.cookies {
                let _ = client.set_cookie(url, cookie);
            }

            let mut req = client.request(method.clone(), url.clone());
            for (k, v) in &opts.headers {
                req = req.header(k.clone(), v.clone());
            }
            for (k, v) in &opts.query {
                req = req.query(k.clone(), v.clone());
            }
            if !opts.form.is_empty() {
                let mut form = MultipartForm::new();
                let mut form_err: Option<String> = None;
                for (name, part) in &opts.form {
                    match part {
                        FormPart::Text(v) => form = form.text(name.clone(), v.clone()),
                        FormPart::File(path) => match form.clone().file(name.clone(), path) {
                            Ok(f) => form = f,
                            Err(e) => form_err = Some(format!("form file {path}: {e}")),
                        },
                    }
                }
                if let Some(e) = form_err {
                    eprintln!("rapidon-http: {e}");
                    return 1;
                }
                req = req.multipart(form);
            } else if let Some(body) = &opts.body {
                req = req.body(body.clone());
                if let Some(ct) = &opts.content_type {
                    if !opts
                        .headers
                        .iter()
                        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    {
                        req = req.header("content-type", ct.clone());
                    }
                }
            }

            let started = Instant::now();
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("rapidon-http: {method_name} {url}: {e}");
                    exit = 1;
                    continue;
                }
            };
            let status = resp.status();
            let version = resp.version();
            let final_url = resp.url().to_string();
            let mut header_lines = format!("{:?} {}\n", version, status);
            for (k, v) in resp.headers().iter() {
                header_lines.push_str(&format!("{}: {}\n", k, v.to_str().unwrap_or("<binary>")));
            }
            // Collect Set-Cookie for the jar file. Note: redirects
            // collapse to the final exchange in the network layer, so
            // intermediate Set-Cookie headers are kept by the in-run
            // jar but cannot be written to the jar file.
            let final_host = host_of(&final_url);
            for v in resp.headers().get_all("set-cookie").iter() {
                if let Ok(s) = v.to_str() {
                    if let Some((pair, _attrs)) = s.split_once(';').map(|(p, a)| (p, a)).or(Some((s, ""))) {
                        if let Some((name, value)) = pair.split_once('=') {
                            let secure = s.to_ascii_lowercase().contains("; secure");
                            jar.retain(|c| !(c.domain == final_host && c.name == name.trim()));
                            jar.push(JarCookie {
                                domain: final_host.clone(),
                                path: "/".to_string(),
                                secure,
                                name: name.trim().to_string(),
                                value: value.trim().to_string(),
                            });
                        }
                    }
                }
            }
            let body = match resp.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("rapidon-http: reading body of {url}: {e}");
                    exit = 1;
                    continue;
                }
            };
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            if !opts.silent {
                eprintln!(
                    "{method_name} {final_url} -> {} ({:?}, {} bytes, {:.1} ms)",
                    status.as_u16(),
                    version,
                    body.len(),
                    elapsed_ms
                );
            }
            if opts.fail && status.as_u16() >= 400 && exit == 0 {
                exit = 22;
            }
            let show_headers = opts.include || opts.head;
            if let Some(dir) = &opts.output_dir {
                let path = format!("{dir}/{seq:04}");
                if let Err(e) = std::fs::write(&path, &body) {
                    eprintln!("rapidon-http: writing {path}: {e}");
                    exit = 1;
                }
                if show_headers {
                    print!("{header_lines}");
                }
            } else if let Some(path) = &opts.output {
                if let Err(e) = std::fs::write(path, &body) {
                    eprintln!("rapidon-http: writing {path}: {e}");
                    exit = 1;
                }
                if show_headers {
                    print!("{header_lines}");
                }
            } else {
                let stdout = std::io::stdout();
                let mut lock = stdout.lock();
                if show_headers {
                    let _ = lock.write_all(header_lines.as_bytes());
                    let _ = lock.write_all(b"\n");
                }
                let _ = lock.write_all(&body);
                let _ = lock.flush();
            }
        }
    }

    if let Some(path) = &opts.cookie_jar {
        if let Err(e) = save_jar(path, &jar) {
            eprintln!("rapidon-http: {e}");
            if exit == 0 {
                exit = 1;
            }
        }
    }
    if let Some(path) = &opts.har {
        match store.export_har_to_file(std::path::Path::new(path), None) {
            Ok(_) => {
                if !opts.silent {
                    eprintln!("HAR: {} exchange(s) -> {path}", store.len());
                }
            }
            Err(e) => {
                eprintln!("rapidon-http: writing HAR {path}: {e:?}");
                if exit == 0 {
                    exit = 1;
                }
            }
        }
    }
    exit
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match parse_args(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("rapidon-http: {e}");
            std::process::exit(2);
        }
    };
    // current_thread: one CLI, sequential requests — smallest runtime,
    // fastest cold start on a phone.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    std::process::exit(rt.block_on(run(opts)));
}
