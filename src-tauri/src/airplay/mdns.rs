//! Bonjour/mDNS advertisement of the `_airplay._tcp` and `_raop._tcp` services.
//! Uses a pure-Rust responder, so Apple's Bonjour service does not need to be installed.

use crate::airplay::{ReceiverConfig, FEATURES_TXT, MODEL, SOURCE_VERSION};
use anyhow::Context;
use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use std::collections::HashMap;
use std::time::Duration;

pub fn airplay_txt(cfg: &ReceiverConfig) -> Vec<(&'static str, String)> {
    vec![
        ("deviceid", cfg.device_id.clone()),
        ("features", FEATURES_TXT.to_string()),
        ("flags", "0x4".to_string()),
        ("model", MODEL.to_string()),
        ("pk", cfg.public_key_hex()),
        ("pi", cfg.pi.clone()),
        ("pw", cfg.access.requires_password().to_string()),
        ("srcvers", SOURCE_VERSION.to_string()),
        ("vv", "2".to_string()),
    ]
}

pub fn raop_txt(cfg: &ReceiverConfig) -> Vec<(&'static str, String)> {
    let pw = cfg.access.requires_password();
    vec![
        ("ch", "2".to_string()),
        ("cn", "0,1,2,3".to_string()),
        ("da", "true".to_string()),
        ("et", "0,3,5".to_string()),
        ("vv", "2".to_string()),
        ("ft", FEATURES_TXT.to_string()),
        ("am", MODEL.to_string()),
        ("md", "0,1,2".to_string()),
        ("rhd", "5.6.0.0".to_string()),
        ("pw", pw.to_string()),
        ("sr", "44100".to_string()),
        ("ss", "16".to_string()),
        ("sv", "false".to_string()),
        ("tp", "UDP".to_string()),
        ("txtvers", "1".to_string()),
        ("sf", if pw { "0x84" } else { "0x4" }.to_string()),
        ("vs", SOURCE_VERSION.to_string()),
        ("vn", "65537".to_string()),
        ("pk", cfg.public_key_hex()),
    ]
}

/// Encodes TXT entries in DNS wire format (length-prefixed `key=value` strings), as returned
/// in the `/info` response.
pub fn txt_wire(entries: &[(&'static str, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, v) in entries {
        let s = format!("{k}={v}");
        let bytes = &s.as_bytes()[..s.len().min(255)];
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out
}

/// DNS labels may only be 63 bytes; RAOP names are `<MAC>@<name>`.
fn truncate_label(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

pub struct Advertiser {
    daemon: ServiceDaemon,
    fullnames: Vec<String>,
}

impl Advertiser {
    pub fn start(cfg: &ReceiverConfig, port: u16) -> anyhow::Result<Self> {
        let daemon = ServiceDaemon::new().context("starting mDNS responder")?;
        // Our listeners are IPv4-only; advertising IPv6/loopback addresses makes some
        // clients try unreachable endpoints first.
        for kind in [IfKind::IPv6, IfKind::LoopbackV4, IfKind::LoopbackV6] {
            let _ = daemon.disable_interface(kind);
        }

        let mac = cfg.device_id.replace(':', "");
        let host = format!("teazplay-{}.local.", mac.to_lowercase());
        let name = truncate_label(&cfg.name, 63);
        let raop_name = truncate_label(&format!("{mac}@{}", cfg.name), 63);

        let to_map = |entries: Vec<(&'static str, String)>| -> HashMap<String, String> {
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect()
        };

        let airplay = ServiceInfo::new(
            "_airplay._tcp.local.",
            &name,
            &host,
            (),
            port,
            to_map(airplay_txt(cfg)),
        )?
        .enable_addr_auto();
        let raop = ServiceInfo::new(
            "_raop._tcp.local.",
            &raop_name,
            &host,
            (),
            port,
            to_map(raop_txt(cfg)),
        )?
        .enable_addr_auto();

        let fullnames = vec![
            airplay.get_fullname().to_string(),
            raop.get_fullname().to_string(),
        ];
        daemon
            .register(airplay)
            .context("registering _airplay._tcp")?;
        daemon.register(raop).context("registering _raop._tcp")?;
        log::info!("advertising \"{}\" on port {port}", cfg.name);
        Ok(Self { daemon, fullnames })
    }

    /// Sends goodbye packets and shuts down the responder.
    pub fn stop(self) {
        for name in &self.fullnames {
            if let Ok(rx) = self.daemon.unregister(name) {
                let _ = rx.recv_timeout(Duration::from_secs(1));
            }
        }
        if let Ok(rx) = self.daemon.shutdown() {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_wire_format() {
        let wire = txt_wire(&[("a", "1".into()), ("bc", "xyz".into())]);
        assert_eq!(wire, b"\x03a=1\x06bc=xyz");
    }

    #[test]
    fn label_truncation_respects_utf8() {
        let s = "ä".repeat(40); // 80 bytes
        let t = truncate_label(&s, 63);
        assert!(t.len() <= 63);
        assert_eq!(t.chars().count(), 31);
    }
}
