//! Minimal binary used to measure the shipped size of the network
//! layer with and without the `http3` feature (docs/round5-d.md):
//!   cargo build --profile release-dist -p rapidon-network --example http_probe
//!   RUSTFLAGS='--cfg reqwest_unstable' cargo build --profile release-dist \
//!       -p rapidon-network --features http3 --example http_probe
//!
//! Usage: http_probe <url> [--http3]

use rapidon_network::{ClientConfig, NetworkClient};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let url = args.get(1).map(|s| s.as_str()).unwrap_or("http://127.0.0.1/");
    let http3 = args.iter().any(|a| a == "--http3");
    let config = ClientConfig::default().http3_prior_knowledge(http3);
    let client = match NetworkClient::new(config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("client error: {e}");
            std::process::exit(2);
        }
    };
    match client.get(url).send().await {
        Ok(resp) => {
            println!("{} {:?}", resp.status(), resp.version());
            let _ = resp.bytes().await;
        }
        Err(e) => {
            eprintln!("request error: {e}");
            std::process::exit(1);
        }
    }
}
