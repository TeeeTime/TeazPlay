//! AirPlay screen-mirroring receiver (legacy pairing + FairPlay v3 + H.264 mirroring).
//!
//! The protocol follows the open-source UxPlay/RPiPlay implementations.

pub mod aac;
pub mod audio;
pub mod auth;
pub mod crypto;
pub mod fairplay;
pub mod info;
pub mod mdns;
pub mod mirror;
pub mod ntp;
pub mod pairing;
pub mod rtsp;
pub mod server;
pub mod session;
pub mod sync;

use anyhow::Context;
use ed25519_dalek::SigningKey;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub const MODEL: &str = "AppleTV3,2";
pub const SOURCE_VERSION: &str = "220.68";
/// Feature bits advertised by UxPlay (screen mirroring, legacy pairing, ...).
pub const FEATURES: u64 = 0x5A7F_FEE6;
pub const FEATURES_TXT: &str = "0x5A7FFEE6,0x0";
pub const DEFAULT_PORT: u16 = 7000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    Open,
    /// A random 4-digit code is shown on this PC and must be entered on the device.
    OnscreenCode,
    Password(String),
}

impl Access {
    pub fn requires_password(&self) -> bool {
        !matches!(self, Access::Open)
    }
}

#[derive(Clone)]
pub struct ReceiverConfig {
    pub name: String,
    /// MAC-address-like identifier, e.g. `AA:BB:CC:DD:EE:FF`.
    pub device_id: String,
    pub pi: String,
    pub signing_key: SigningKey,
    pub access: Access,
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
}

impl ReceiverConfig {
    pub fn public_key(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    pub fn public_key_hex(&self) -> String {
        hex::encode(self.public_key())
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    SessionStarted {
        session: u64,
        client: String,
    },
    VideoFormat {
        session: u64,
        width: u32,
        height: u32,
        avcc: Vec<u8>,
    },
    VideoFrame {
        session: u64,
        keyframe: bool,
        /// How long the viewer should hold the decoded frame (A/V sync); 0 = show at once.
        delay_us: u32,
        data: Vec<u8>,
    },
    VideoPaused {
        session: u64,
    },
    VideoResumed {
        session: u64,
    },
    SessionEnded {
        session: u64,
    },
    ShowAccessCode {
        code: String,
    },
    HideAccessCode,
}

/// Receives events from the protocol layer. `emit` must not block.
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, event: Event);

    /// Opens an audio output for a new audio stream; `None` disables audio playback.
    /// Called from a blocking context.
    fn open_audio(&self) -> Option<Arc<dyn AudioSink>> {
        None
    }
}

/// Destination for decoded audio (interleaved stereo f32 at `sample_rate`).
pub trait AudioSink: Send + Sync + 'static {
    fn sample_rate(&self) -> u32;
    /// Queues samples; `play_at` is when the first one should be heard (A/V sync), or
    /// `None` to play as soon as possible.
    fn push(&self, stereo: &[f32], play_at: Option<std::time::Instant>);
    /// Drops buffered audio (RTSP FLUSH, e.g. when the device pauses or seeks).
    fn flush(&self);
    /// Returns true once after `flush` was called.
    fn take_flush(&self) -> bool;
}

pub struct Receiver {
    cancel: CancellationToken,
    shared: Arc<server::Shared>,
    advertiser: Option<mdns::Advertiser>,
    port: u16,
}

impl Receiver {
    pub async fn start(cfg: ReceiverConfig, sink: Arc<dyn EventSink>) -> anyhow::Result<Self> {
        let listener = match TcpListener::bind(("0.0.0.0", DEFAULT_PORT)).await {
            Ok(l) => l,
            Err(e) => {
                log::warn!("port {DEFAULT_PORT} unavailable ({e}), using a random port");
                TcpListener::bind(("0.0.0.0", 0))
                    .await
                    .context("binding control port")?
            }
        };
        let port = listener.local_addr()?.port();
        let advertiser = mdns::Advertiser::start(&cfg, port)?;
        let shared = Arc::new(server::Shared::new(cfg, sink));
        let cancel = CancellationToken::new();
        tokio::spawn(server::accept_loop(
            listener,
            shared.clone(),
            cancel.clone(),
        ));
        Ok(Self {
            cancel,
            shared,
            advertiser: Some(advertiser),
            port,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Disconnects the currently mirroring device, if any.
    pub fn disconnect(&self) {
        self.shared.sessions.cancel_active();
    }

    pub async fn stop(mut self) {
        self.cancel.cancel();
        self.shared.sessions.cancel_active();
        if let Some(adv) = self.advertiser.take() {
            let _ = tokio::task::spawn_blocking(move || adv.stop()).await;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn test_config() -> ReceiverConfig {
        ReceiverConfig {
            name: "Test Receiver".into(),
            device_id: "02:11:22:33:44:55".into(),
            pi: "2e388006-13ba-4041-9a67-25dd4a43d536".into(),
            signing_key: SigningKey::from_bytes(&[1u8; 32]),
            access: Access::Open,
            width: 1920,
            height: 1080,
            max_fps: 60,
        }
    }
}
