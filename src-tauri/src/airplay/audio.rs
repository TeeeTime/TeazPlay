//! Mirroring audio: RTP over UDP, AES-128-CBC encrypted AAC-ELD (or AAC-LC) frames.
//!
//! Each RTP payload is decrypted with a fresh CBC state (key = session key, IV = `eiv`
//! from SETUP); only whole 16-byte blocks are encrypted, a trailing partial block is plain.
//! Retransmitted packets arrive on the control port wrapped in a 4-byte header.

use crate::airplay::aac::{AacDecoder, ASC_AAC_ELD, ASC_AAC_LC};
use crate::airplay::sync::{q32_to_ns, SyncClock};
use crate::airplay::AudioSink;
use aes::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio_util::sync::CancellationToken;

/// AirPlay `ct` (compression type) values.
pub const CT_AAC_LC: u64 = 4;
pub const CT_AAC_ELD: u64 = 8;

#[derive(Clone, Copy)]
pub struct AudioParams {
    pub compression: u64,
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

/// Linear gain shared between the control connection (SET_PARAMETER volume) and playback.
#[derive(Debug)]
pub struct Volume(AtomicU32);

impl Default for Volume {
    fn default() -> Self {
        Self(AtomicU32::new(1.0f32.to_bits()))
    }
}

impl Volume {
    pub fn gain(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    /// AirPlay volume is in dB: -30 (quietest) … 0 (full); -144 means muted.
    pub fn set_db(&self, db: f32) {
        let gain = if !db.is_finite() || db <= -30.0 {
            0.0
        } else {
            10f32.powf(db.min(0.0) / 20.0)
        };
        self.0.store(gain.to_bits(), Ordering::Relaxed);
    }
}

/// Parses a `text/parameters` body such as `volume: -11.250000\r\n`.
pub fn parse_volume(body: &[u8]) -> Option<f32> {
    let text = std::str::from_utf8(body).ok()?;
    text.lines()
        .find_map(|l| l.trim().strip_prefix("volume:"))
        .and_then(|v| v.trim().parse().ok())
}

pub struct RtpPacket<'a> {
    pub seq: u16,
    pub timestamp: u32,
    pub payload: &'a [u8],
}

pub fn parse_rtp(buf: &[u8]) -> Option<RtpPacket<'_>> {
    if buf.len() < 12 || buf[0] >> 6 != 2 {
        return None;
    }
    Some(RtpPacket {
        seq: u16::from_be_bytes([buf[2], buf[3]]),
        timestamp: u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
        payload: &buf[12..],
    })
}

/// Decrypts whole AES blocks in CBC mode; a trailing partial block stays as-is.
pub fn decrypt_payload(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let cipher = aes::Aes128::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    let whole = data.len() / 16 * 16;
    for block in data[..whole].chunks_exact_mut(16) {
        let mut cur = [0u8; 16];
        cur.copy_from_slice(block);
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= p;
        }
        prev = cur;
    }
}

/// Drops duplicates and packets that arrive after newer ones were already played.
#[derive(Default)]
pub struct SeqFilter {
    last: Option<u16>,
}

impl SeqFilter {
    pub fn accept(&mut self, seq: u16) -> bool {
        match self.last {
            Some(last) => {
                let diff = seq.wrapping_sub(last);
                if diff == 0 || diff >= 0x8000 {
                    return false;
                }
                self.last = Some(seq);
                true
            }
            None => {
                self.last = Some(seq);
                true
            }
        }
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// RTP timestamp unit: all AirPlay audio formats use 44.1 kHz.
const RTP_RATE: i64 = 44_100;

/// Sync packet (control port, type 0x54): RTP timestamp `[4..8]` is played at device
/// NTP time `[8..16]`.
pub fn parse_sync(p: &[u8]) -> Option<(u32, i64)> {
    if p.len() < 20 || p[1] & 0x7f != 0x54 {
        return None;
    }
    let rtp = u32::from_be_bytes(p[4..8].try_into().unwrap());
    let ntp = u64::from_be_bytes(p[8..16].try_into().unwrap());
    Some((rtp, q32_to_ns(ntp)))
}

/// Device time (ns) at which the sample with RTP timestamp `rtp` should play.
pub fn rtp_to_device_time(sync: (u32, i64), rtp: u32) -> i64 {
    let delta = rtp.wrapping_sub(sync.0) as i32 as i64;
    sync.1 + delta * 1_000_000_000 / RTP_RATE
}

pub fn asc_for(compression: u64) -> Option<&'static [u8]> {
    match compression {
        CT_AAC_ELD => Some(&ASC_AAC_ELD),
        CT_AAC_LC => Some(&ASC_AAC_LC),
        _ => None,
    }
}

pub async fn run(
    data: UdpSocket,
    control: UdpSocket,
    params: AudioParams,
    sink: Arc<dyn AudioSink>,
    volume: Arc<Volume>,
    clock: Arc<SyncClock>,
    cancel: CancellationToken,
) {
    let Some(asc) = asc_for(params.compression) else {
        log::warn!(
            "unsupported audio compression type {}; audio disabled",
            params.compression
        );
        return drain_both(data, control, cancel).await;
    };
    let mut decoder_rate = sink.sample_rate();
    let Some(mut decoder) = AacDecoder::new(asc, decoder_rate) else {
        log::error!("could not open AAC decoder; audio disabled");
        return drain_both(data, control, cancel).await;
    };
    log::info!(
        "audio stream started (ct={}, output {} Hz)",
        params.compression,
        sink.sample_rate()
    );

    let mut filter = SeqFilter::default();
    let mut buf = vec![0u8; 4096];
    let mut ctrl_buf = vec![0u8; 4096];
    let mut scratch: Vec<u8> = Vec::with_capacity(4096);
    let mut samples: Vec<f32> = Vec::new();
    let mut errors = 0u32;
    let mut sync: Option<(u32, i64)> = None;
    let mut packets = 0u64;
    clock.set_audio_active(true);

    loop {
        let packet: &[u8] = tokio::select! {
            _ = cancel.cancelled() => break,
            r = data.recv_from(&mut buf) => match r {
                Ok((n, _)) => &buf[..n],
                Err(_) => { tokio::time::sleep(Duration::from_millis(5)).await; continue; }
            },
            r = control.recv_from(&mut ctrl_buf) => match r {
                // 0x56 = retransmitted audio packet, wrapped in a 4-byte header.
                Ok((n, _)) if n > 16 && ctrl_buf[1] & 0x7f == 0x56 => &ctrl_buf[4..n],
                Ok((n, _)) => {
                    if let Some(s) = parse_sync(&ctrl_buf[..n]) {
                        if sync.is_none() {
                            log::debug!("first audio sync packet");
                        }
                        sync = Some(s);
                    }
                    continue;
                }
                Err(_) => continue,
            },
        };

        let Some(rtp) = parse_rtp(packet) else {
            continue;
        };
        if rtp.payload.is_empty() {
            continue;
        }
        if !filter.accept(rtp.seq) {
            continue;
        }
        if sink.take_flush() {
            filter.reset();
            filter.accept(rtp.seq);
        }

        scratch.clear();
        scratch.extend_from_slice(rtp.payload);
        decrypt_payload(&params.key, &params.iv, &mut scratch);

        // The output device changed (e.g. headphones) and runs at another sample rate.
        let rate = sink.sample_rate();
        if rate != decoder_rate {
            match AacDecoder::new(asc, rate) {
                Some(d) => {
                    log::info!("audio output now {rate} Hz, decoder reconfigured");
                    decoder = d;
                    decoder_rate = rate;
                }
                None => log::error!("could not reopen AAC decoder for {rate} Hz"),
            }
        }

        match decoder.decode(&scratch) {
            Ok(pcm) if !pcm.is_empty() => {
                let gain = volume.gain();
                samples.clear();
                samples.extend(pcm.iter().map(|s| s * gain));
                let play_at = sync
                    .and_then(|s| clock.audio_presentation(rtp_to_device_time(s, rtp.timestamp)))
                    .map(|local| clock.instant_at(local));
                packets += 1;
                if packets % 2000 == 1 {
                    log::info!(
                        "a/v sync: {}, playout delay {} ms",
                        if play_at.is_some() {
                            "active"
                        } else {
                            "not yet established"
                        },
                        clock.latency() / 1_000_000
                    );
                }
                sink.push(&samples, play_at);
            }
            Ok(_) => {}
            Err(code) => {
                errors += 1;
                if errors <= 5 || errors.is_power_of_two() {
                    log::debug!("AAC decode error {code} ({errors} so far)");
                }
            }
        }
    }
    clock.set_audio_active(false);
    log::info!("audio stream stopped");
}

/// Test helper: the sender side of [`decrypt_payload`].
#[cfg(test)]
pub fn encrypt_payload(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    use aes::cipher::BlockEncrypt;
    let cipher = aes::Aes128::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    let whole = data.len() / 16 * 16;
    for block in data[..whole].chunks_exact_mut(16) {
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= p;
        }
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
        prev.copy_from_slice(block);
    }
}

async fn drain_both(data: UdpSocket, control: UdpSocket, cancel: CancellationToken) {
    tokio::join!(
        crate::airplay::ntp::drain(data, cancel.clone()),
        crate::airplay::ntp::drain(control, cancel)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cbc_roundtrip_keeps_partial_block_plain() {
        let key = [7u8; 16];
        let iv = [3u8; 16];
        let plain: Vec<u8> = (0..37u8).collect();
        let mut data = plain.clone();
        encrypt_payload(&key, &iv, &mut data);
        assert_ne!(&data[..32], &plain[..32]);
        assert_eq!(&data[32..], &plain[32..]);
        decrypt_payload(&key, &iv, &mut data);
        assert_eq!(data, plain);
    }

    #[test]
    fn rtp_parsing() {
        let mut p = vec![0x80, 0xe0, 0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 2];
        p.extend_from_slice(b"abc");
        let r = parse_rtp(&p).unwrap();
        assert_eq!(r.seq, 0x1234);
        assert_eq!(r.payload, b"abc");
        assert!(parse_rtp(&p[..8]).is_none());
        p[0] = 0x40;
        assert!(parse_rtp(&p).is_none());
    }

    #[test]
    fn sync_packet_maps_rtp_to_device_time() {
        let mut p = [0u8; 20];
        p[0] = 0x90;
        p[1] = 0xd4;
        p[4..8].copy_from_slice(&1000u32.to_be_bytes());
        p[8..16].copy_from_slice(&(5u64 << 32).to_be_bytes()); // 5 s
        let s = parse_sync(&p).unwrap();
        assert_eq!(s, (1000, 5_000_000_000));
        assert_eq!(rtp_to_device_time(s, 1000 + 44_100), 6_000_000_000);
        assert_eq!(rtp_to_device_time(s, 1000 - 441), 4_990_000_000);
        // RTP timestamps wrap around.
        let w = (u32::MAX - 10, 0);
        assert_eq!(rtp_to_device_time(w, 33), 44 * 1_000_000_000 / 44_100);
    }

    #[test]
    fn seq_filter_handles_wraparound_and_late_packets() {
        let mut f = SeqFilter::default();
        assert!(f.accept(65534));
        assert!(f.accept(65535));
        assert!(f.accept(0));
        assert!(!f.accept(0)); // duplicate
        assert!(!f.accept(65535)); // late
        assert!(f.accept(5)); // gap is fine
    }

    #[test]
    fn volume_mapping() {
        let v = Volume::default();
        assert_eq!(v.gain(), 1.0);
        v.set_db(-144.0);
        assert_eq!(v.gain(), 0.0);
        v.set_db(-20.0);
        assert!((v.gain() - 0.1).abs() < 1e-4);
        v.set_db(0.0);
        assert_eq!(v.gain(), 1.0);
        assert_eq!(parse_volume(b"volume: -11.500000\r\n"), Some(-11.5));
        assert_eq!(parse_volume(b"progress: 1/2/3\r\n"), None);
    }
}
