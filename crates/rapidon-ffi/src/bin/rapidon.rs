//! `rapidon` — the RAPIDON command-line tool (spec §16).
//!
//! Lives in `rapidon-ffi` on purpose: it is the HTTP/capture CLI over
//! `rapidon-network` + `rapidon-capture` and deliberately does not
//! link the Obscura/V8 engine, so it stays a few MiB like librapidon.
//! Browser automation stays in `rapidon-driver`; `rapidon driver …`
//! execs it (sibling of this executable, else `$RAPIDON_DRIVER`, else
//! PATH) so users get one entry point without a fat binary.
//!
//! Usage:
//!   rapidon get  <url> [--proxy URL] [--timeout MS] [-H "Name: value"]
//!                      [-o FILE] [--har FILE] [-i]
//!   rapidon post <url> [--data TEXT | --data-file FILE]
//!                      [--content-type TYPE] [same options as get]
//!   rapidon driver [rapidon-driver args...]
//!   rapidon version | --version
//!   rapidon help | --help
//!
//! Exit codes: 0 = HTTP response received (any status), 1 = transport
//! or usage error, 2 = driver binary not found for `rapidon driver`.
//! A configured proxy that cannot be reached is an error — there is
//! never a silent direct-connection fallback.

use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use rapidon_capture::{client_with_capture, CaptureConfig, CaptureStore};
use rapidon_network::{ClientConfig, Method, ProxyConfig};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage() -> &'static str {
    "rapidon — RAPIDON HTTP/capture CLI (no V8 linked; browser = rapidon-driver)\n\
     \n\
     Usage:\n\
     \x20 rapidon get  <url> [options]\n\
     \x20 rapidon post <url> [--data TEXT | --data-file FILE] [options]\n\
     \x20 rapidon driver [rapidon-driver args...]   exec rapidon-driver\n\
     \x20 rapidon version | --version\n\
     \x20 rapidon help | --help\n\
     \n\
     Options:\n\
     \x20 --proxy <url>        http/https/socks5/socks5h proxy (no silent fallback)\n\
     \x20 --timeout <ms>       total request timeout (default 30000)\n\
     \x20 -H, --header <h>     request header \"Name: value\" (repeatable)\n\
     \x20 --content-type <t>   POST content type (default application/json with --data)\n\
     \x20 -o, --output <file>  write response body to file instead of stdout\n\
     \x20 --har <file>         also record the exchange and export HAR 1.2\n\
     \x20 -i, --include        print status line + response headers before body\n"
}

struct Options {
    method: Method,
    url: String,
    proxy: Option<String>,
    timeout_ms: u64,
    headers: Vec<(String, String)>,
    data: Option<Vec<u8>>,
    content_type: Option<String>,
    output: Option<String>,
    har: Option<String>,
    include: bool,
}

fn parse(args: &[String], method: Method) -> Result<Options, String> {
    let mut opts = Options {
        method,
        url: String::new(),
        proxy: None,
        timeout_ms: 30_000,
        headers: Vec::new(),
        data: None,
        content_type: None,
        output: None,
        har: None,
        include: false,
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let mut take = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg.as_str() {
            "--proxy" => opts.proxy = Some(take("--proxy")?),
            "--timeout" => {
                opts.timeout_ms = take("--timeout")?
                    .parse()
                    .map_err(|_| "--timeout must be a number of milliseconds".to_string())?
            }
            "-H" | "--header" => {
                let h = take("--header")?;
                let (name, value) = h
                    .split_once(':')
                    .ok_or_else(|| format!("header {h:?} must look like \"Name: value\""))?;
                opts.headers
                    .push((name.trim().to_string(), value.trim().to_string()));
            }
            "--data" => opts.data = Some(take("--data")?.into_bytes()),
            "--data-file" => {
                let path = take("--data-file")?;
                opts.data = Some(
                    std::fs::read(&path)
                        .map_err(|e| format!("cannot read --data-file {path}: {e}"))?,
                );
            }
            "--content-type" => opts.content_type = Some(take("--content-type")?),
            "-o" | "--output" => opts.output = Some(take("--output")?),
            "--har" => opts.har = Some(take("--har")?),
            "-i" | "--include" => opts.include = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other} (see rapidon help)"))
            }
            other => {
                if !opts.url.is_empty() {
                    return Err(format!("unexpected extra argument {other:?}"));
                }
                opts.url = other.to_string();
            }
        }
        i += 1;
    }
    if opts.url.is_empty() {
        return Err("missing URL (see rapidon help)".to_string());
    }
    Ok(opts)
}

async fn run_http(opts: Options) -> Result<(), String> {
    let mut config = ClientConfig::default();
    config.timeout = Some(Duration::from_millis(opts.timeout_ms));
    if let Some(proxy) = &opts.proxy {
        config.proxy = Some(
            ProxyConfig::new(proxy.clone()).map_err(|e| format!("invalid proxy: {e}"))?,
        );
    }
    let store = opts
        .har
        .as_ref()
        .map(|_| Arc::new(CaptureStore::new(CaptureConfig::default())));
    let client = match &store {
        Some(store) => client_with_capture(config, store.clone()),
        None => rapidon_network::NetworkClient::new(config),
    }
    .map_err(|e| e.to_string())?;

    let mut req = client.request(opts.method, &opts.url);
    for (name, value) in &opts.headers {
        req = req.header(name, value);
    }
    if let Some(data) = &opts.data {
        req = req.body(data.clone());
        let ct = opts
            .content_type
            .clone()
            .unwrap_or_else(|| "application/json".to_string());
        req = req.header("content-type", ct);
    } else if let Some(ct) = &opts.content_type {
        req = req.header("content-type", ct);
    }

    let resp = req
        .send_buffered()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    let version = resp.version();
    let final_url = resp.url().to_string();
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let body = resp.bytes().await.map_err(|e| e.to_string())?;

    if opts.include {
        println!("{version:?} {status} {final_url}");
        for (name, value) in &headers {
            println!("{name}: {value}");
        }
        println!();
    } else {
        eprintln!("{status} {final_url} ({} bytes)", body.len());
    }
    match &opts.output {
        Some(path) => std::fs::write(path, &body)
            .map_err(|e| format!("cannot write --output {path}: {e}"))?,
        None => {
            std::io::stdout()
                .write_all(&body)
                .map_err(|e| e.to_string())?;
            if !body.ends_with(b"\n") {
                println!();
            }
        }
    }
    if let (Some(store), Some(path)) = (&store, &opts.har) {
        std::fs::write(path, store.export_har())
            .map_err(|e| format!("cannot write --har {path}: {e}"))?;
        eprintln!("HAR exported to {path} ({} exchange(s))", store.len());
    }
    Ok(())
}

fn run_driver(args: &[String]) -> ExitCode {
    // Sibling of this executable first, then $RAPIDON_DRIVER, then PATH.
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("rapidon-driver"));
        }
    }
    if let Ok(p) = std::env::var("RAPIDON_DRIVER") {
        candidates.push(p.into());
    }
    candidates.push("rapidon-driver".into());
    for candidate in &candidates {
        let mut cmd = std::process::Command::new(candidate);
        cmd.args(args);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let err = cmd.exec();
            if err.kind() != std::io::ErrorKind::NotFound {
                eprintln!("rapidon: cannot exec {}: {err}", candidate.display());
                return ExitCode::from(2);
            }
        }
        #[cfg(not(unix))]
        match cmd.status() {
            Ok(status) => {
                return ExitCode::from(status.code().unwrap_or(1) as u8);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("rapidon: cannot run {}: {e}", candidate.display());
                return ExitCode::from(2);
            }
        }
    }
    eprintln!(
        "rapidon: rapidon-driver not found (looked next to this executable, \
         in $RAPIDON_DRIVER, and on PATH). Build it with: \
         cargo build --profile release-dist -p rapidon-webdriver"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(|s| s.as_str()) else {
        eprint!("{}", usage());
        return ExitCode::from(1);
    };
    match command {
        "version" | "--version" | "-V" => {
            println!("rapidon {VERSION}");
            ExitCode::SUCCESS
        }
        "help" | "--help" | "-h" => {
            print!("{}", usage());
            ExitCode::SUCCESS
        }
        "driver" => run_driver(&args[1..]),
        "get" | "post" => {
            let method = if command == "get" { Method::GET } else { Method::POST };
            let opts = match parse(&args[1..], method) {
                Ok(o) => o,
                Err(e) => {
                    eprintln!("rapidon: {e}");
                    return ExitCode::from(1);
                }
            };
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");
            match runtime.block_on(run_http(opts)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("rapidon: {e}");
                    ExitCode::from(1)
                }
            }
        }
        other => {
            eprintln!("rapidon: unknown command {other:?}\n\n{}", usage());
            ExitCode::from(1)
        }
    }
}
