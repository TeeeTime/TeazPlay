//! Receives the mirroring video stream (TCP, 128-byte header + payload per packet).
//!
//! Packet header layout (little endian), see UxPlay `raop_rtp_mirror.c`:
//! * `0..4`   payload size
//! * `4`      payload type: 0 = encrypted video (AVCC NAL units), 1 = codec data (avcC), 2/5 = info
//! * `5`      0x10 marks an IDR frame
//! * `6`      option: 0x56/0x5e = stream paused (device locked/asleep), 0x16/0x1e = active
//! * `8..16`  timestamp
//! * `40..48` source width/height (f32), `56..64` width/height (f32) for codec packets

use crate::airplay::crypto::Aes128Ctr;
use crate::airplay::sync::{video_timestamp_ns, SyncClock};
use crate::airplay::{Event, EventSink};
use ctr::cipher::StreamCipher;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const HEADER_LEN: usize = 128;
const MAX_PAYLOAD: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Header {
    pub payload_size: usize,
    pub kind: u8,
    pub flags: u8,
    pub option: u8,
    pub timestamp: u64,
    pub width: f32,
    pub height: f32,
    pub source_width: f32,
    pub source_height: f32,
}

pub fn parse_header(h: &[u8; HEADER_LEN]) -> Header {
    let f32_at = |i: usize| f32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    Header {
        payload_size: u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize,
        kind: h[4],
        flags: h[5],
        option: h[6],
        timestamp: u64::from_le_bytes(h[8..16].try_into().unwrap()),
        source_width: f32_at(40),
        source_height: f32_at(44),
        width: f32_at(56),
        height: f32_at(60),
    }
}

impl Header {
    /// Display size of the stream, preferring the explicit width/height fields.
    pub fn dimensions(&self) -> (u32, u32) {
        let valid = |w: f32, h: f32| w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0;
        if valid(self.width, self.height) {
            (self.width as u32, self.height as u32)
        } else if valid(self.source_width, self.source_height) {
            (self.source_width as u32, self.source_height as u32)
        } else {
            (0, 0)
        }
    }

    pub fn is_pause(&self) -> bool {
        self.option == 0x56 || self.option == 0x5e
    }
}

/// Walks 4-byte big-endian length-prefixed NAL units. Returns `None` when malformed,
/// otherwise whether an IDR (type 5) NAL unit is present.
pub fn scan_avcc(payload: &[u8]) -> Option<bool> {
    let mut pos = 0usize;
    let mut idr = false;
    let mut count = 0;
    while pos < payload.len() {
        if pos + 4 > payload.len() {
            return None;
        }
        let len = u32::from_be_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if len == 0 || len > payload.len() - pos {
            return None;
        }
        let header = payload[pos];
        if header & 0x80 != 0 {
            return None; // forbidden_zero_bit
        }
        if header & 0x1f == 5 {
            idr = true;
        }
        pos += len;
        count += 1;
    }
    (count > 0).then_some(idr)
}

/// Presentation delay for a frame so it lines up with the audio. Only applied while audio is
/// playing; otherwise frames are shown immediately for the lowest latency.
fn frame_delay_us(clock: &SyncClock, raw_timestamp: u64) -> u32 {
    let Some(present) = clock.video_presentation(video_timestamp_ns(raw_timestamp)) else {
        return 0;
    };
    if !clock.audio_active() {
        return 0;
    }
    ((present - clock.now()) / 1_000).clamp(0, 1_000_000) as u32
}

pub async fn run(
    listener: TcpListener,
    mut cipher: Aes128Ctr,
    session: u64,
    sink: Arc<dyn EventSink>,
    clock: Arc<SyncClock>,
    cancel: CancellationToken,
) {
    let accept = tokio::select! {
        _ = cancel.cancelled() => return,
        r = tokio::time::timeout(Duration::from_secs(30), listener.accept()) => r,
    };
    let mut stream = match accept {
        Ok(Ok((s, peer))) => {
            log::info!("mirror stream connected from {peer}");
            s
        }
        Ok(Err(e)) => {
            log::warn!("mirror accept failed: {e}");
            return;
        }
        Err(_) => {
            log::warn!("mirror stream: client never connected");
            return;
        }
    };
    drop(listener);
    let _ = stream.set_nodelay(true);

    let mut header = [0u8; HEADER_LEN];
    let mut payload = Vec::new();
    let mut paused = false;
    let mut last_format: Option<(u32, u32, Vec<u8>)> = None;
    let mut warned_codec = false;

    loop {
        let read = tokio::select! {
            _ = cancel.cancelled() => break,
            r = stream.read_exact(&mut header) => r,
        };
        if let Err(e) = read {
            log::info!("mirror stream closed: {e}");
            break;
        }
        let h = parse_header(&header);
        if h.payload_size > MAX_PAYLOAD {
            log::warn!("mirror payload too large ({}), closing", h.payload_size);
            break;
        }
        payload.resize(h.payload_size, 0);
        let read = tokio::select! {
            _ = cancel.cancelled() => break,
            r = stream.read_exact(&mut payload) => r,
        };
        if let Err(e) = read {
            log::info!("mirror stream closed mid-packet: {e}");
            break;
        }

        match h.kind {
            0 => {
                cipher.apply_keystream(&mut payload);
                match scan_avcc(&payload) {
                    Some(idr) => sink.emit(Event::VideoFrame {
                        session,
                        keyframe: idr || h.flags == 0x10,
                        delay_us: frame_delay_us(&clock, h.timestamp),
                        data: payload.clone(),
                    }),
                    None => log::debug!(
                        "dropping undecodable video packet ({} bytes)",
                        payload.len()
                    ),
                }
            }
            1 => {
                if h.is_pause() {
                    if !paused {
                        paused = true;
                        log::info!("video paused (device locked or asleep)");
                        sink.emit(Event::VideoPaused { session });
                    }
                    continue;
                }
                if payload.is_empty() || payload[0] != 1 {
                    if !warned_codec {
                        warned_codec = true;
                        log::error!("client sent a non-H.264 codec configuration; ignoring");
                    }
                    continue;
                }
                if paused {
                    paused = false;
                    log::info!("video resumed");
                    sink.emit(Event::VideoResumed { session });
                }
                let (width, height) = h.dimensions();
                // iOS repeats the unchanged configuration e.g. after unlocking. Re-sending it
                // would reset the decoder, which then has to wait for a rare keyframe.
                if last_format.as_ref() == Some(&(width, height, payload.clone())) {
                    log::debug!("video format unchanged ({width}x{height})");
                    continue;
                }
                last_format = Some((width, height, payload.clone()));
                log::info!("video format {width}x{height}");
                sink.emit(Event::VideoFormat {
                    session,
                    width,
                    height,
                    avcc: payload.clone(),
                });
            }
            _ => {} // heartbeats / streaming reports
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codec_header() {
        let mut h = [0u8; 128];
        h[0..4].copy_from_slice(&40u32.to_le_bytes());
        h[4] = 1;
        h[6] = 0x16;
        h[8..16].copy_from_slice(&123456u64.to_le_bytes());
        h[40..44].copy_from_slice(&1920f32.to_le_bytes());
        h[44..48].copy_from_slice(&1080f32.to_le_bytes());
        h[56..60].copy_from_slice(&886f32.to_le_bytes());
        h[60..64].copy_from_slice(&1920f32.to_le_bytes());
        let p = parse_header(&h);
        assert_eq!(p.payload_size, 40);
        assert_eq!(p.kind, 1);
        assert_eq!(p.timestamp, 123456);
        assert_eq!(p.dimensions(), (886, 1920));
        assert!(!p.is_pause());
    }

    #[test]
    fn dimensions_fall_back_to_source() {
        let mut h = [0u8; 128];
        h[40..44].copy_from_slice(&1280f32.to_le_bytes());
        h[44..48].copy_from_slice(&720f32.to_le_bytes());
        assert_eq!(parse_header(&h).dimensions(), (1280, 720));
    }

    #[test]
    fn scans_nal_units() {
        // SEI (6) + IDR (5)
        let mut p = vec![0, 0, 0, 2, 0x06, 0xff, 0, 0, 0, 3, 0x65, 1, 2];
        assert_eq!(scan_avcc(&p), Some(true));
        // non-IDR slice
        let q = vec![0, 0, 0, 2, 0x41, 0x9a];
        assert_eq!(scan_avcc(&q), Some(false));
        // truncated
        p.truncate(11);
        assert_eq!(scan_avcc(&p), None);
        // forbidden bit
        assert_eq!(scan_avcc(&[0, 0, 0, 1, 0x80]), None);
        assert_eq!(scan_avcc(&[]), None);
    }
}
