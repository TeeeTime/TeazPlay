//! Audio/video synchronization.
//!
//! The device stamps video frames and audio packets with times from its own clock. The
//! timing channel (NTP-style request/response, see `ntp.rs`) tells us how that clock maps
//! to ours. Both streams are then played at `device time + offset + latency`, where
//! `latency` is a shared playout delay that adapts to how late frames/packets arrive.
//!
//! All times are nanoseconds in NTP epoch (since 1900). Local times are derived from a
//! monotonic clock so wall-clock adjustments don't disturb playback.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const NTP_UNIX_OFFSET_SECS: u64 = 2_208_988_800;
const NS: i64 = 1_000_000_000;
const MS: i64 = 1_000_000;

/// Starting playout delay until real measurements are available.
const INITIAL_LATENCY: i64 = 150 * MS;
const MIN_LATENCY: i64 = 40 * MS;
const MAX_LATENCY: i64 = 600 * MS;
/// Headroom on top of observed lateness: decode + render for video,
/// decode + output-device buffering for audio.
const VIDEO_MARGIN: i64 = 35 * MS;
const AUDIO_MARGIN: i64 = 60 * MS;
/// How fast the delay may shrink again after a late burst (per observation).
const DECAY_PER_SAMPLE: i64 = MS / 20;
/// Device timestamps further than this from "now" are considered unusable.
const SANITY_LIMIT: i64 = 3 * NS;
const TIMING_SAMPLES: usize = 8;

/// Converts an NTP Q32.32 timestamp to nanoseconds.
pub fn q32_to_ns(q: u64) -> i64 {
    let secs = (q >> 32) as i64;
    let frac = (((q & 0xffff_ffff) as u128 * NS as u128) >> 32) as i64;
    secs * NS + frac
}

pub fn ns_to_q32(ns: i64) -> u64 {
    let ns = ns.max(0) as u64;
    let secs = ns / NS as u64;
    let frac = (((ns % NS as u64) as u128) << 32) / NS as u128;
    (secs << 32) | frac as u64
}

/// Mirroring video timestamps omit the 1900→1970 seconds that the timing and audio sync
/// timestamps include; adds them back.
pub fn video_timestamp_ns(raw: u64) -> i64 {
    q32_to_ns(raw.wrapping_add(NTP_UNIX_OFFSET_SECS << 32))
}

#[derive(Debug, Clone, Copy)]
struct TimingSample {
    rtt: i64,
    offset: i64,
}

pub struct SyncClock {
    start: Instant,
    start_ntp: i64,
    /// remote - local, valid once `has_offset` is set.
    offset: AtomicI64,
    has_offset: AtomicBool,
    samples: Mutex<Vec<TimingSample>>,
    latency: AtomicI64,
    video_need: AtomicI64,
    audio_need: AtomicI64,
    audio_active: AtomicBool,
    warned: AtomicBool,
}

impl Default for SyncClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncClock {
    pub fn new() -> Self {
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            start: Instant::now(),
            start_ntp: (unix.as_nanos() as i64) + NTP_UNIX_OFFSET_SECS as i64 * NS,
            offset: AtomicI64::new(0),
            has_offset: AtomicBool::new(false),
            samples: Mutex::new(Vec::new()),
            latency: AtomicI64::new(INITIAL_LATENCY),
            video_need: AtomicI64::new(INITIAL_LATENCY - VIDEO_MARGIN),
            audio_need: AtomicI64::new(0),
            audio_active: AtomicBool::new(false),
            warned: AtomicBool::new(false),
        }
    }

    /// Current local time (NTP epoch, ns), monotonic.
    pub fn now(&self) -> i64 {
        self.start_ntp + self.start.elapsed().as_nanos() as i64
    }

    pub fn now_q32(&self) -> u64 {
        ns_to_q32(self.now())
    }

    pub fn instant_at(&self, local: i64) -> Instant {
        let since_start = (local - self.start_ntp).max(0) as u64;
        self.start + Duration::from_nanos(since_start)
    }

    /// Adds a timing exchange: t1 = our send, t2 = device receive, t3 = device send,
    /// t4 = our receive. Keeps the offset of the lowest-RTT recent sample.
    pub fn add_timing_sample(&self, t1: i64, t2: i64, t3: i64, t4: i64) {
        let rtt = (t4 - t1) - (t3 - t2);
        if !(0..NS).contains(&rtt) {
            return;
        }
        let offset = ((t2 - t1) + (t3 - t4)) / 2;
        let mut samples = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        samples.push(TimingSample { rtt, offset });
        if samples.len() > TIMING_SAMPLES {
            samples.remove(0);
        }
        let best = samples.iter().min_by_key(|s| s.rtt).copied().unwrap();
        self.offset.store(best.offset, Ordering::Relaxed);
        if !self.has_offset.swap(true, Ordering::Relaxed) {
            log::info!(
                "clock sync established (rtt {:.1} ms)",
                best.rtt as f64 / MS as f64
            );
        }
    }

    /// Maps a device timestamp to local time, if the clocks are synchronized and the result
    /// is plausible.
    pub fn to_local(&self, remote: i64) -> Option<i64> {
        if !self.has_offset.load(Ordering::Relaxed) {
            return None;
        }
        let local = remote - self.offset.load(Ordering::Relaxed);
        if (local - self.now()).abs() > SANITY_LIMIT {
            if !self.warned.swap(true, Ordering::Relaxed) {
                log::warn!(
                    "device timestamps are {:.1} s off the synchronized clock; A/V sync disabled",
                    (local - self.now()) as f64 / NS as f64
                );
            }
            return None;
        }
        Some(local)
    }

    pub fn latency(&self) -> i64 {
        self.latency.load(Ordering::Relaxed)
    }

    pub fn set_audio_active(&self, active: bool) {
        self.audio_active.store(active, Ordering::Relaxed);
        if !active {
            self.audio_need.store(0, Ordering::Relaxed);
            self.recompute();
        }
    }

    pub fn audio_active(&self) -> bool {
        self.audio_active.load(Ordering::Relaxed)
    }

    fn observe(&self, need: &AtomicI64, lateness: i64, margin: i64) {
        let sample = lateness + margin;
        let prev = need.load(Ordering::Relaxed);
        need.store(sample.max(prev - DECAY_PER_SAMPLE), Ordering::Relaxed);
        self.recompute();
    }

    fn recompute(&self) {
        let v = self.video_need.load(Ordering::Relaxed);
        let a = self.audio_need.load(Ordering::Relaxed);
        self.latency
            .store(v.max(a).clamp(MIN_LATENCY, MAX_LATENCY), Ordering::Relaxed);
    }

    /// Records how late a video frame arrived; returns its presentation time (local).
    pub fn video_presentation(&self, remote: i64) -> Option<i64> {
        let local = self.to_local(remote)?;
        self.observe(&self.video_need, self.now() - local, VIDEO_MARGIN);
        Some(local + self.latency())
    }

    /// Records how late an audio packet arrived; returns its presentation time (local).
    pub fn audio_presentation(&self, remote: i64) -> Option<i64> {
        let local = self.to_local(remote)?;
        self.observe(&self.audio_need, self.now() - local, AUDIO_MARGIN);
        Some(local + self.latency())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q32_conversions_roundtrip() {
        let ns = 3_900_000_000 * NS + 123_456_789;
        let back = q32_to_ns(ns_to_q32(ns));
        assert!((back - ns).abs() <= 1);
        assert_eq!(q32_to_ns(1 << 31), NS / 2);
    }

    #[test]
    fn video_timestamps_get_ntp_epoch() {
        let raw = 100u64 << 32; // 100 s since boot
        assert_eq!(
            video_timestamp_ns(raw),
            (100 + NTP_UNIX_OFFSET_SECS as i64) * NS
        );
    }

    #[test]
    fn offset_from_timing_samples() {
        let c = SyncClock::new();
        let t1 = c.now();
        let true_offset = 5 * NS; // device clock is 5 s ahead
                                  // 2 ms each way.
        let t2 = t1 + 2 * MS + true_offset;
        let t3 = t2 + MS;
        let t4 = t1 + 5 * MS;
        assert!(c.to_local(t1 + true_offset).is_none());
        c.add_timing_sample(t1, t2, t3, t4);
        let local = c.to_local(t1 + true_offset).unwrap();
        assert!((local - t1).abs() < MS / 10);

        // A sample with a huge RTT doesn't replace the good one.
        c.add_timing_sample(t1, t2 + 300 * MS, t3 + 300 * MS, t4 + 900 * MS);
        let local = c.to_local(t1 + true_offset).unwrap();
        assert!((local - t1).abs() < MS / 10);
    }

    #[test]
    fn implausible_timestamps_are_rejected() {
        let c = SyncClock::new();
        let t = c.now();
        c.add_timing_sample(t, t, t, t);
        assert!(c.to_local(t + 10 * NS).is_none());
        assert!(c.to_local(t + 100 * MS).is_some());
    }

    #[test]
    fn latency_follows_late_streams_and_decays() {
        let c = SyncClock::new();
        let t = c.now();
        c.add_timing_sample(t, t, t, t);
        // Video arriving 200 ms after its timestamp raises the shared delay.
        let now = c.now();
        let p = c.video_presentation(now - 200 * MS).unwrap();
        assert!(c.latency() >= 200 * MS + VIDEO_MARGIN - MS);
        assert!(p > now);
        // Prompt frames slowly bring it back down, but never below the minimum.
        for _ in 0..100_000 {
            c.video_presentation(c.now());
        }
        assert!(c.latency() < 100 * MS);
        assert!(c.latency() >= MIN_LATENCY);
    }
}
