//! AirPlay timing channel: the receiver sends NTP-style timing requests to the device's
//! timing port. Replies give the offset between the device clock and ours (see `sync.rs`).
//!
//! Packet layout (32 bytes, big endian): `[0x80, 0xd2|0xd3, 0x00, 0x07, 0,0,0,0,
//! origin(8..16), receive(16..24), transmit(24..32)]`; 0xd2 = request, 0xd3 = reply.

use crate::airplay::sync::{q32_to_ns, SyncClock};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio_util::sync::CancellationToken;

/// Requests are sent quickly at first to establish sync, then every few seconds.
const FAST_REQUESTS: u32 = 5;
const FAST_INTERVAL: Duration = Duration::from_millis(250);
const SLOW_INTERVAL: Duration = Duration::from_secs(3);

pub fn request_packet(transmit: u64) -> [u8; 32] {
    let mut p = [0u8; 32];
    p[0] = 0x80;
    p[1] = 0xd2;
    p[3] = 0x07;
    p[24..32].copy_from_slice(&transmit.to_be_bytes());
    p
}

/// Extracts (origin, receive, transmit) from a timing reply, as ns.
pub fn parse_reply(p: &[u8]) -> Option<(i64, i64, i64)> {
    if p.len() < 32 || p[1] & 0x7f != 0x53 {
        return None;
    }
    let at = |i: usize| q32_to_ns(u64::from_be_bytes(p[i..i + 8].try_into().unwrap()));
    Some((at(8), at(16), at(24)))
}

pub async fn run(
    socket: UdpSocket,
    remote: SocketAddr,
    clock: Arc<SyncClock>,
    cancel: CancellationToken,
) {
    let mut buf = [0u8; 256];
    let mut sent = 0u32;
    let mut next = tokio::time::Instant::now();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep_until(next) => {
                if let Err(e) = socket.send_to(&request_packet(clock.now_q32()), remote).await {
                    log::debug!("timing request failed: {e}");
                }
                sent += 1;
                next += if sent < FAST_REQUESTS { FAST_INTERVAL } else { SLOW_INTERVAL };
            }
            r = socket.recv_from(&mut buf) => match r {
                Ok((n, _)) => {
                    let t4 = clock.now();
                    if let Some((t1, t2, t3)) = parse_reply(&buf[..n]) {
                        clock.add_timing_sample(t1, t2, t3, t4);
                    }
                }
                // Windows reports ICMP "port unreachable" as a recv error; just keep going.
                Err(e) => log::trace!("timing recv: {e}"),
            }
        }
    }
}

/// Drains a UDP socket until cancelled (used when audio playback is disabled).
pub async fn drain(socket: UdpSocket, cancel: CancellationToken) {
    let mut buf = vec![0u8; 4096];
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            r = socket.recv_from(&mut buf) => {
                if let Err(e) = r {
                    log::trace!("udp drain: {e}");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::airplay::sync::ns_to_q32;

    #[test]
    fn request_layout() {
        let p = request_packet(0x0102030405060708);
        assert_eq!(&p[..4], &[0x80, 0xd2, 0x00, 0x07]);
        assert_eq!(&p[24..], &[1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn parses_reply() {
        let mut p = [0u8; 32];
        p[0] = 0x80;
        p[1] = 0xd3;
        p[8..16].copy_from_slice(&ns_to_q32(1_000_000_000).to_be_bytes());
        p[16..24].copy_from_slice(&ns_to_q32(2_000_000_000).to_be_bytes());
        p[24..32].copy_from_slice(&ns_to_q32(3_000_000_000).to_be_bytes());
        let (t1, t2, t3) = parse_reply(&p).unwrap();
        assert!((t1 - 1_000_000_000).abs() <= 1);
        assert!((t2 - 2_000_000_000).abs() <= 1);
        assert!((t3 - 3_000_000_000).abs() <= 1);
        p[1] = 0xd2;
        assert!(parse_reply(&p).is_none());
    }

    /// A simulated device answering timing requests with a clock 42 s ahead.
    #[tokio::test]
    async fn establishes_offset_with_device() {
        let device = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let device_addr = device.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            while let Ok((n, from)) = device.recv_from(&mut buf).await {
                if n < 32 {
                    continue;
                }
                let clock = SyncClock::new();
                let device_now = ns_to_q32(clock.now() + 42_000_000_000);
                let mut reply = [0u8; 32];
                reply[0] = 0x80;
                reply[1] = 0xd3;
                reply[3] = 0x07;
                reply[8..16].copy_from_slice(&buf[24..32]);
                reply[16..24].copy_from_slice(&device_now.to_be_bytes());
                reply[24..32].copy_from_slice(&device_now.to_be_bytes());
                let _ = device.send_to(&reply, from).await;
            }
        });

        let clock = Arc::new(SyncClock::new());
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let cancel = CancellationToken::new();
        tokio::spawn(run(socket, device_addr, clock.clone(), cancel.clone()));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let device_time = clock.now() + 42_000_000_000;
        let local = clock.to_local(device_time).expect("synchronized");
        assert!((local - clock.now()).abs() < 20_000_000);
        cancel.cancel();
    }
}
