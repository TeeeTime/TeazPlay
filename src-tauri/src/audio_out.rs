//! Audio playback on the default Windows output device (WASAPI via cpal).
//!
//! The output keeps track of *when* the queued samples will actually be heard (using the
//! device latency cpal reports). Timed pushes (A/V sync) are aligned to their target time by
//! inserting silence or dropping samples; untimed pushes get a small jitter cushion.
//!
//! The stream lives on its own thread, which can switch devices mid-session: on request,
//! when the Windows default changes (if following it), or when the device disappears.

use crate::airplay::AudioSink;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Cushion for untimed audio when the queue runs dry.
const UNTIMED_CUSHION: Duration = Duration::from_millis(80);
/// Deviations below this are tolerated (corrections are audible).
const TOLERANCE: Duration = Duration::from_millis(20);
/// Upper bound for queued audio; beyond that the oldest audio is dropped.
const MAX_QUEUE: Duration = Duration::from_millis(1000);
const DEFAULT_DEVICE_LATENCY_NS: i64 = 30_000_000;
/// How often the audio thread checks for device changes (new default, unplugged device).
const DEVICE_POLL: Duration = Duration::from_secs(2);

struct Buffer {
    samples: VecDeque<f32>, // interleaved stereo
    /// When the sample at the front of the queue will be heard (set by the audio callback).
    front_play: Option<Instant>,
}

struct Shared {
    buf: Mutex<Buffer>,
    rate: AtomicU32,
    device_latency_ns: AtomicI64,
    flush: AtomicBool,
    /// Set by the stream error callback (e.g. the device was unplugged).
    failed: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        Self {
            buf: Mutex::new(Buffer {
                samples: VecDeque::new(),
                front_play: None,
            }),
            rate: AtomicU32::new(48_000),
            device_latency_ns: AtomicI64::new(DEFAULT_DEVICE_LATENCY_NS),
            flush: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        }
    }

    fn rate(&self) -> u32 {
        self.rate.load(Ordering::Relaxed)
    }
}

/// How to fit a push into the timeline.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// Silence frames to insert before the new samples.
    pub silence: usize,
    /// Frames to drop from the start of the new samples (playing too late).
    pub skip: usize,
}

/// Decides how to align a push of audio that should start at `target`, given that the
/// currently queued audio ends (will have been heard) at `queue_end`.
pub fn plan_push(queue_end: Instant, target: Instant, rate: u32) -> Plan {
    let frames = |d: Duration| (d.as_secs_f64() * rate as f64).round() as usize;
    if target > queue_end + TOLERANCE {
        Plan {
            silence: frames((target - queue_end).min(MAX_QUEUE)),
            skip: 0,
        }
    } else if queue_end > target + TOLERANCE {
        Plan {
            silence: 0,
            skip: frames(queue_end - target),
        }
    } else {
        Plan {
            silence: 0,
            skip: 0,
        }
    }
}

enum Command {
    /// Switch to this device (`None` = follow the Windows default).
    Switch(Option<String>),
    Stop,
}

pub struct CpalSink {
    shared: Arc<Shared>,
    commands: mpsc::Sender<Command>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputDevice {
    /// Stable identifier (stored in the settings).
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Lists the available output devices. Call from a background thread (WASAPI/COM).
pub fn list_devices() -> Vec<OutputDevice> {
    let host = cpal::default_host();
    let default_id = host
        .default_output_device()
        .and_then(|d| d.id().ok())
        .map(|id| id.to_string());
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|d| {
            let id = d.id().ok()?.to_string();
            let name = d
                .description()
                .map(|desc| desc.name().to_string())
                .unwrap_or_else(|_| id.clone());
            Some(OutputDevice {
                is_default: default_id.as_deref() == Some(id.as_str()),
                id,
                name,
            })
        })
        .collect()
}

fn device_id(d: &cpal::Device) -> Option<String> {
    d.id().ok().map(|id| id.to_string())
}

fn device_name(d: &cpal::Device) -> String {
    d.description()
        .map(|desc| desc.name().to_string())
        .unwrap_or_default()
}

/// The device with the given ID, or the system default if it is not available.
fn find_device(host: &cpal::Host, id: Option<&str>) -> Option<cpal::Device> {
    if let Some(wanted) = id {
        let found = host
            .output_devices()
            .ok()
            .and_then(|mut devices| devices.find(|d| device_id(d).as_deref() == Some(wanted)));
        if found.is_some() {
            return found;
        }
    }
    host.default_output_device()
}

impl CpalSink {
    /// Opens the given output device (`None` = Windows default). Blocks until it is running.
    pub fn start(device_id: Option<String>) -> anyhow::Result<Self> {
        let shared = Arc::new(Shared::new());
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (commands, rx) = mpsc::channel::<Command>();
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("audio-out".into())
            .spawn(move || run_output(thread_shared, device_id, rx, ready_tx))?;
        ready_rx
            .recv()
            .map_err(|_| anyhow::anyhow!("audio thread exited"))?
            .map_err(|e| anyhow::anyhow!(e))?;
        Ok(Self { shared, commands })
    }

    /// Moves playback to another device without interrupting the session.
    pub fn set_device(&self, device_id: Option<String>) {
        let _ = self.commands.send(Command::Switch(device_id));
    }
}

impl Drop for CpalSink {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
    }
}

impl AudioSink for CpalSink {
    fn sample_rate(&self) -> u32 {
        self.shared.rate()
    }

    fn push(&self, stereo: &[f32], play_at: Option<Instant>) {
        let rate = self.shared.rate();
        let now = Instant::now();
        let latency = Duration::from_nanos(
            self.shared.device_latency_ns.load(Ordering::Relaxed).max(0) as u64,
        );
        let mut b = self.shared.buf.lock().unwrap_or_else(|e| e.into_inner());
        let queued = b.samples.len() / 2;
        let queue_end = match b.front_play {
            Some(front) if queued > 0 && front + latency >= now => {
                front + Duration::from_secs_f64(queued as f64 / rate as f64)
            }
            _ => now + latency,
        };
        let target = play_at.unwrap_or(if queued == 0 {
            now + latency + UNTIMED_CUSHION
        } else {
            queue_end
        });

        let plan = plan_push(queue_end, target, rate);
        if plan.silence > 0 {
            b.samples.extend(std::iter::repeat_n(0.0, plan.silence * 2));
        }
        let skip = (plan.skip * 2).min(stereo.len());
        b.samples.extend(stereo[skip..].iter().copied());

        let max = (MAX_QUEUE.as_secs_f64() * rate as f64) as usize * 2;
        if b.samples.len() > max {
            let excess = b.samples.len() - max;
            b.samples.drain(..excess & !1);
        }
    }

    fn flush(&self) {
        let mut b = self.shared.buf.lock().unwrap_or_else(|e| e.into_inner());
        b.samples.clear();
        self.shared.flush.store(true, Ordering::Relaxed);
    }

    fn take_flush(&self) -> bool {
        self.shared.flush.swap(false, Ordering::Relaxed)
    }
}

struct Output {
    _stream: cpal::Stream,
    device_id: Option<String>,
}

/// Owns the (non-Send) cpal stream and reopens it when the target device changes.
fn run_output(
    shared: Arc<Shared>,
    mut wanted: Option<String>,
    commands: mpsc::Receiver<Command>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    let host = cpal::default_host();
    let mut current = match open_stream(&host, &shared, wanted.as_deref()) {
        Ok(out) => {
            let _ = ready.send(Ok(()));
            Some(out)
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };

    loop {
        let reopen = match commands.recv_timeout(DEVICE_POLL) {
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Command::Switch(id)) => {
                wanted = id;
                true
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Reopen if the stream failed, or the device we should be using changed:
                // a new Windows default, the chosen device was unplugged, or it came back.
                let target = find_device(&host, wanted.as_deref()).and_then(|d| device_id(&d));
                shared.failed.load(Ordering::Relaxed)
                    || current.as_ref().map(|c| &c.device_id) != Some(&target)
            }
        };
        if reopen {
            current = None; // release the old device first
            match open_stream(&host, &shared, wanted.as_deref()) {
                Ok(out) => current = Some(out),
                Err(e) => log::warn!("audio output unavailable, retrying: {e}"),
            }
        }
    }
}

fn open_stream(
    host: &cpal::Host,
    shared: &Arc<Shared>,
    wanted: Option<&str>,
) -> Result<Output, String> {
    let device = find_device(host, wanted).ok_or("no audio output device")?;
    let id = device_id(&device);
    let name = device_name(&device);
    if wanted.is_some() && id.as_deref() != wanted {
        log::warn!("selected audio device not available, using the Windows default");
    }
    let supported = device
        .default_output_config()
        .map_err(|e| format!("no output config: {e}"))?;
    let rate = supported.sample_rate();
    let channels = supported.channels() as usize;

    // Queued samples were resampled for the previous device; start the new one clean.
    {
        let mut b = shared.buf.lock().unwrap_or_else(|e| e.into_inner());
        b.samples.clear();
        b.front_play = None;
    }
    shared.rate.store(rate, Ordering::Relaxed);
    shared
        .device_latency_ns
        .store(DEFAULT_DEVICE_LATENCY_NS, Ordering::Relaxed);
    shared.failed.store(false, Ordering::Relaxed);

    let config = supported.config();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, config, channels, shared.clone()),
        SampleFormat::I16 => build::<i16>(&device, config, channels, shared.clone()),
        SampleFormat::I32 => build::<i32>(&device, config, channels, shared.clone()),
        SampleFormat::U16 => build::<u16>(&device, config, channels, shared.clone()),
        other => return Err(format!("unsupported output sample format {other:?}")),
    }?;
    stream
        .play()
        .map_err(|e| format!("cannot start audio: {e}"))?;
    log::info!("audio output \"{name}\": {rate} Hz, {channels} channels");
    Ok(Output {
        _stream: stream,
        device_id: id,
    })
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, String> {
    let on_error = shared.clone();
    device
        .build_output_stream::<T, _, _>(
            config,
            move |out: &mut [T], info| {
                let ts = info.timestamp();
                let lat = ts.playback.duration_since(ts.callback);
                if !lat.is_zero() {
                    shared
                        .device_latency_ns
                        .store(lat.as_nanos() as i64, Ordering::Relaxed);
                }
                fill(out, channels, &shared);
            },
            move |e| {
                log::warn!("audio output error: {e}");
                on_error.failed.store(true, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| format!("cannot open audio stream: {e}"))
}

fn fill<T: SizedSample + FromSample<f32>>(out: &mut [T], channels: usize, shared: &Shared) {
    let channels = channels.max(1);
    let frames = out.len() / channels;
    let latency =
        Duration::from_nanos(shared.device_latency_ns.load(Ordering::Relaxed).max(0) as u64);
    let mut b = shared.buf.lock().unwrap_or_else(|e| e.into_inner());
    for frame in out.chunks_mut(channels) {
        let (l, r) = if b.samples.len() >= 2 {
            (
                b.samples.pop_front().unwrap_or(0.0),
                b.samples.pop_front().unwrap_or(0.0),
            )
        } else {
            (0.0, 0.0)
        };
        match frame.len() {
            1 => frame[0] = T::from_sample((l + r) * 0.5),
            _ => {
                for (i, s) in frame.iter_mut().enumerate() {
                    *s = T::from_sample(match i {
                        0 => l,
                        1 => r,
                        _ => 0.0,
                    });
                }
            }
        }
    }
    // What remains in the queue is heard after this callback's buffer.
    b.front_play = Some(
        Instant::now() + latency + Duration::from_secs_f64(frames as f64 / shared.rate() as f64),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_inserts_silence_when_early() {
        let now = Instant::now();
        let p = plan_push(now, now + Duration::from_millis(100), 48_000);
        assert_eq!(
            p,
            Plan {
                silence: 4800,
                skip: 0
            }
        );
    }

    #[test]
    fn plan_skips_when_late() {
        let now = Instant::now();
        let p = plan_push(now + Duration::from_millis(50), now, 48_000);
        assert_eq!(
            p,
            Plan {
                silence: 0,
                skip: 2400
            }
        );
    }

    #[test]
    fn plan_tolerates_small_drift() {
        let now = Instant::now();
        let p = plan_push(now, now + Duration::from_millis(10), 48_000);
        assert_eq!(
            p,
            Plan {
                silence: 0,
                skip: 0
            }
        );
    }

    /// Needs a real output device, so it is not run in CI: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn opens_default_device_and_plays_silence() {
        assert!(!list_devices().is_empty());
        let sink = CpalSink::start(None).expect("audio output");
        assert!(sink.sample_rate() >= 8_000);
        let silence = vec![0.0f32; sink.sample_rate() as usize / 5 * 2];
        sink.push(&silence, None);
        sink.push(&silence, Some(Instant::now() + Duration::from_millis(400)));
        std::thread::sleep(Duration::from_millis(300));
        // Switching devices mid-stream keeps the sink usable.
        let other = list_devices()
            .into_iter()
            .find(|d| !d.is_default)
            .map(|d| d.id);
        sink.set_device(other);
        std::thread::sleep(Duration::from_millis(500));
        assert!(sink.sample_rate() >= 8_000);
        sink.push(&silence, None);
        sink.set_device(None);
        std::thread::sleep(Duration::from_millis(500));
        sink.flush();
        assert!(sink.take_flush());
    }
}
