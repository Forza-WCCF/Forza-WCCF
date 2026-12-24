//! Shared helpers for the 2005-06 lobby tests: an in-process iroh test relay whose self-signed certificate is also
//! written as a PEM file, so the `wccf0506-link` binary can trust it with `--relay-ca` (as a self-hosted relay's CA).

use iroh_relay::server::{
    AllowAll, CertConfig, QuicConfig, RelayConfig as RelayServerConfig, RelayUrls, Server,
    ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap, RelayQuicConfig};
use std::fs;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

/// The built `wccf0506-link`, its tunnel's UDP on 127.0.0.1 alone (no Windows Firewall prompt).
#[allow(dead_code)]
pub fn link() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_wccf0506-link"));
    c.env("VSLINK_TEST_LOOPBACK", "1");
    c
}

pub struct Relay {
    #[allow(dead_code)]
    pub map: RelayMap,
    #[allow(dead_code)]
    pub url: String,
    pub ca_pem: PathBuf,
    /// The relay's own HTTPS listener address (what a proxy in front of it forwards to).
    #[allow(dead_code)]
    pub https: SocketAddr,
    _server: Server,
    _rt: tokio::runtime::Runtime,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.ca_pem);
    }
}

/// A loopback iroh relay with QUIC, as `iroh::test_utils::run_relay_server`, plus its CA certificate as PEM.
pub fn relay(name: &str) -> Relay {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (certs, server_config) = iroh_relay::server::testing::self_signed_tls_certs_and_config();
    let https_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let tls = TlsConfig::from_https_listener(https_listener, CertConfig::Manual { server_config })
        .unwrap();
    let relay_url = format!("https://{}", tls.https_bind_addr);
    let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.tls = Some(tls);
    relay.key_cache_capacity = Some(1024);
    relay.access = Arc::new(AllowAll);
    relay.relay_urls = Some(RelayUrls::new([relay_url.parse().unwrap()]).unwrap());
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    config.quic = Some(QuicConfig::new((Ipv4Addr::LOCALHOST, 0)));
    let server = rt.block_on(Server::spawn(config)).unwrap();
    let https = server.https_addr().unwrap();
    let url = format!("https://{https}");
    let quic = server.quic_addr().map(|a| RelayQuicConfig::new(a.port()));
    let map: RelayMap = RelayConfig::new(url.parse().unwrap(), quic).into();
    let ca_pem =
        std::env::temp_dir().join(format!("vslink_relay_{name}_{}.pem", std::process::id()));
    fs::write(&ca_pem, pem(certs[0].as_ref())).unwrap();
    Relay {
        map,
        url,
        ca_pem,
        https,
        _server: server,
        _rt: rt,
    }
}

/// A [`RelayMap`] for a proxy at `front` that forwards TCP to the relay's [`Relay::https`] listener, with no QUIC
/// address discovery: all tunnel traffic crosses the proxy.
#[allow(dead_code)]
pub fn relay_map_via(front: SocketAddr) -> RelayMap {
    let url = format!("https://{front}").parse().unwrap();
    RelayConfig::new(url, None).into()
}

/// A DER certificate as PEM (`-----BEGIN CERTIFICATE-----`).
fn pem(der: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut body = String::new();
    for chunk in der.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        body.push(TABLE[(n >> 18 & 63) as usize] as char);
        body.push(TABLE[(n >> 12 & 63) as usize] as char);
        body.push(if chunk.len() > 1 {
            TABLE[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        body.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap());
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}
