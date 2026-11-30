//! Persistent receiver identity: device ID (MAC-style), pairing key and `pi` UUID.
//! Keeping these stable lets Apple devices recognize the receiver across restarts.

use anyhow::Context;
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdentityFile {
    device_id: String,
    pi: String,
    ed25519_seed: String,
}

#[derive(Clone)]
pub struct Identity {
    pub device_id: String,
    pub pi: String,
    pub signing_key: SigningKey,
}

impl Identity {
    pub fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("identity.json");
        if let Ok(text) = std::fs::read_to_string(&path) {
            match Self::parse(&text) {
                Ok(id) => return Ok(id),
                Err(e) => log::warn!("identity file invalid ({e:#}), generating a new one"),
            }
        }
        let id = Self::generate();
        std::fs::create_dir_all(dir)?;
        let file = IdentityFile {
            device_id: id.device_id.clone(),
            pi: id.pi.clone(),
            ed25519_seed: hex::encode(id.signing_key.to_bytes()),
        };
        std::fs::write(&path, serde_json::to_string_pretty(&file)?)
            .context("writing identity file")?;
        Ok(id)
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        let f: IdentityFile = serde_json::from_str(text)?;
        let seed: [u8; 32] = hex::decode(&f.ed25519_seed)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("bad key length"))?;
        anyhow::ensure!(f.device_id.len() == 17, "bad device id");
        Ok(Self {
            device_id: f.device_id,
            pi: f.pi,
            signing_key: SigningKey::from_bytes(&seed),
        })
    }

    fn generate() -> Self {
        let mut mac: [u8; 6] = rand::random();
        // Locally administered, unicast.
        mac[0] = (mac[0] | 0x02) & 0xfe;
        let device_id = mac
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        Self {
            device_id,
            pi: random_uuid(),
            signing_key: SigningKey::from_bytes(&rand::random()),
        }
    }
}

fn random_uuid() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_persisted() {
        let dir = std::env::temp_dir().join(format!("teazplay-id-{}", rand::random::<u64>()));
        let a = Identity::load_or_create(&dir).unwrap();
        let b = Identity::load_or_create(&dir).unwrap();
        assert_eq!(a.device_id, b.device_id);
        assert_eq!(a.pi, b.pi);
        assert_eq!(a.signing_key.to_bytes(), b.signing_key.to_bytes());
        assert_eq!(a.device_id.len(), 17);
        let first = u8::from_str_radix(&a.device_id[..2], 16).unwrap();
        assert_eq!(first & 0x03, 0x02);
        assert_eq!(a.pi.len(), 36);
        std::fs::remove_dir_all(dir).ok();
    }
}
