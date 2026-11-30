//! Bridges receiver events to the UI: opens/closes the viewer window, sizes it to the
//! device's aspect ratio and streams H.264 access units to the webview (decoded there with
//! WebCodecs) over a binary IPC channel.

use crate::airplay::{AudioSink, Event, EventSink};
use crate::app;
use crate::audio_out::CpalSink;
use std::sync::{Arc, Mutex, Weak};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

pub const VIEWER_LABEL: &str = "viewer";
pub const CODE_LABEL: &str = "code";

pub const MSG_CONFIG: u8 = 1;
pub const MSG_FRAME: u8 = 2;
pub const MSG_PAUSED: u8 = 3;
pub const MSG_RESUMED: u8 = 4;
pub const MSG_RESET: u8 = 5;

/// Frames kept while the viewer window is still loading (~15 s at 60 fps).
const MAX_BACKLOG: usize = 900;

pub fn encode_config(width: u32, height: u32, avcc: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(9 + avcc.len());
    m.push(MSG_CONFIG);
    m.extend_from_slice(&width.to_le_bytes());
    m.extend_from_slice(&height.to_le_bytes());
    m.extend_from_slice(avcc);
    m
}

/// `[2, keyframe, delay_us (u32 LE), AVCC data...]`
pub fn encode_frame(keyframe: bool, delay_us: u32, data: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(6 + data.len());
    m.push(MSG_FRAME);
    m.push(keyframe as u8);
    m.extend_from_slice(&delay_us.to_le_bytes());
    m.extend_from_slice(data);
    m
}

#[derive(Default)]
struct HubState {
    session: Option<u64>,
    client: String,
    config: Option<Vec<u8>>,
    size: Option<(u32, u32)>,
    backlog: Vec<Vec<u8>>,
    paused: bool,
    channel: Option<Channel<InvokeResponseBody>>,
    access_code: Option<String>,
}

impl HubState {
    /// Sends to the attached viewer; returns false if there is none.
    fn send(&mut self, msg: Vec<u8>) -> bool {
        match &self.channel {
            Some(ch) => {
                if ch.send(InvokeResponseBody::Raw(msg)).is_err() {
                    self.channel = None;
                }
                true
            }
            None => false,
        }
    }
}

pub struct ViewerHub {
    app: AppHandle,
    state: Mutex<HubState>,
    /// The audio output of the current session, for switching devices mid-stream.
    audio_out: Mutex<Weak<CpalSink>>,
}

impl ViewerHub {
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            state: Mutex::new(HubState::default()),
            audio_out: Mutex::new(Weak::new()),
        }
    }

    /// Moves the sound of a running session to another output device.
    pub fn switch_audio_device(&self, device_id: Option<String>) {
        let current = self
            .audio_out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade();
        if let Some(sink) = current {
            log::info!("switching audio output");
            sink.set_device(device_id);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called by the viewer page once it is ready to decode.
    pub fn attach(&self, channel: Channel<InvokeResponseBody>) {
        let mut st = self.lock();
        let mut pending = Vec::new();
        if let Some(c) = &st.config {
            pending.push(c.clone());
        }
        pending.append(&mut st.backlog);
        if st.paused {
            pending.push(vec![MSG_PAUSED]);
        }
        for msg in pending {
            let _ = channel.send(InvokeResponseBody::Raw(msg));
        }
        st.channel = Some(channel);
    }

    pub fn detach(&self) {
        self.lock().channel = None;
    }

    pub fn client_name(&self) -> Option<String> {
        let st = self.lock();
        st.session.map(|_| st.client.clone())
    }

    pub fn access_code(&self) -> Option<String> {
        self.lock().access_code.clone()
    }

    fn open_viewer(&self, client: &str) {
        let app = self.app.clone();
        let title = format!("{client} – TeazPlay");
        let fullscreen = app::settings(&app).fullscreen_on_connect;
        if let Some(w) = app.get_webview_window(VIEWER_LABEL) {
            let _ = w.set_title(&title);
            let _ = w.show();
            let _ = w.set_focus();
            return;
        }
        let result =
            WebviewWindowBuilder::new(&app, VIEWER_LABEL, WebviewUrl::App("viewer.html".into()))
                .title(title)
                .inner_size(960.0, 540.0)
                .min_inner_size(200.0, 200.0)
                .fullscreen(fullscreen)
                .background_color(tauri::window::Color(0, 0, 0, 255))
                .theme(Some(tauri::Theme::Dark))
                .focused(true)
                .center()
                .build();
        if let Err(e) = result {
            log::error!("failed to open viewer window: {e}");
        }
    }

    fn close_viewer(&self) {
        if let Some(w) = self.app.get_webview_window(VIEWER_LABEL) {
            // destroy() does not emit CloseRequested, so this is not treated as a user disconnect.
            let _ = w.destroy();
        }
    }

    /// Resizes the viewer to the stream's aspect ratio, fitting within 80% of the monitor.
    fn fit_viewer(&self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let Some(w) = self.app.get_webview_window(VIEWER_LABEL) else {
            return;
        };
        if w.is_fullscreen().unwrap_or(false) || w.is_maximized().unwrap_or(false) {
            return;
        }
        let monitor = w
            .current_monitor()
            .ok()
            .flatten()
            .or_else(|| w.primary_monitor().ok().flatten());
        let (mw, mh) = monitor
            .map(|m| (m.size().width as f64, m.size().height as f64))
            .unwrap_or((1920.0, 1080.0));
        let scale = (mw * 0.8 / width as f64).min(mh * 0.8 / height as f64);
        let size = PhysicalSize::new(
            (width as f64 * scale).round() as u32,
            (height as f64 * scale).round() as u32,
        );
        let _ = w.set_size(size);
        let _ = w.center();
    }

    fn show_code_window(&self) {
        let _ = self.app.emit("access-code", self.access_code());
        if let Some(w) = self.app.get_webview_window(CODE_LABEL) {
            let _ = w.show();
            let _ = w.set_focus();
            return;
        }
        let result =
            WebviewWindowBuilder::new(&self.app, CODE_LABEL, WebviewUrl::App("code.html".into()))
                .title("AirPlay code – TeazPlay")
                .inner_size(420.0, 280.0)
                .resizable(false)
                .maximizable(false)
                .minimizable(false)
                .always_on_top(true)
                .theme(Some(tauri::Theme::Dark))
                .background_color(tauri::window::Color(0x15, 0x17, 0x1c, 255))
                .focused(true)
                .center()
                .build();
        if let Err(e) = result {
            log::error!("failed to open code window: {e}");
        }
    }

    fn hide_code_window(&self) {
        if let Some(w) = self.app.get_webview_window(CODE_LABEL) {
            let _ = w.destroy();
        }
    }
}

impl EventSink for ViewerHub {
    fn open_audio(&self) -> Option<Arc<dyn AudioSink>> {
        if !app::settings(&self.app).play_audio {
            log::info!("audio playback disabled in settings");
            return None;
        }
        match CpalSink::start(app::settings(&self.app).audio_device) {
            Ok(sink) => {
                let sink = Arc::new(sink);
                *self.audio_out.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&sink);
                Some(sink)
            }
            Err(e) => {
                log::warn!("no audio output available: {e:#}");
                None
            }
        }
    }

    fn emit(&self, event: Event) {
        match event {
            Event::SessionStarted { session, client } => {
                {
                    let mut st = self.lock();
                    st.session = Some(session);
                    st.client = client.clone();
                    st.config = None;
                    st.size = None;
                    st.backlog.clear();
                    st.paused = false;
                    st.send(vec![MSG_RESET]);
                }
                self.open_viewer(&client);
                app::on_session_changed(&self.app, Some(client));
            }
            Event::VideoFormat {
                session,
                width,
                height,
                avcc,
            } => {
                let resize = {
                    let mut st = self.lock();
                    if st.session != Some(session) {
                        return;
                    }
                    let msg = encode_config(width, height, &avcc);
                    if st.config.as_ref() == Some(&msg) {
                        return; // unchanged: keep the decoder running
                    }
                    st.config = Some(msg.clone());
                    st.backlog.clear();
                    st.send(msg);
                    let changed = st.size != Some((width, height));
                    st.size = Some((width, height));
                    changed
                };
                if resize {
                    self.fit_viewer(width, height);
                }
            }
            Event::VideoFrame {
                session,
                keyframe,
                delay_us,
                data,
            } => {
                let mut st = self.lock();
                if st.session != Some(session) {
                    return;
                }
                let msg = encode_frame(keyframe, delay_us, &data);
                if st.channel.is_some() {
                    st.send(msg);
                } else if keyframe {
                    st.backlog.clear();
                    st.backlog.push(msg);
                } else if !st.backlog.is_empty() {
                    if st.backlog.len() >= MAX_BACKLOG {
                        st.backlog.clear(); // wait for the next keyframe
                    } else {
                        st.backlog.push(msg);
                    }
                }
            }
            Event::VideoPaused { session } | Event::VideoResumed { session } => {
                let paused = matches!(event, Event::VideoPaused { .. });
                let mut st = self.lock();
                if st.session == Some(session) {
                    st.paused = paused;
                    st.send(vec![if paused { MSG_PAUSED } else { MSG_RESUMED }]);
                }
            }
            Event::SessionEnded { session } => {
                {
                    let mut st = self.lock();
                    if st.session != Some(session) {
                        return; // a stale session that was already taken over
                    }
                    *st = HubState {
                        access_code: st.access_code.take(),
                        ..HubState::default()
                    };
                }
                self.close_viewer();
                app::on_session_changed(&self.app, None);
            }
            Event::ShowAccessCode { code } => {
                self.lock().access_code = Some(code);
                self.show_code_window();
            }
            Event::HideAccessCode => {
                self.lock().access_code = None;
                self.hide_code_window();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_encoding() {
        let c = encode_config(888, 1920, &[1, 2, 3]);
        assert_eq!(c[0], MSG_CONFIG);
        assert_eq!(u32::from_le_bytes(c[1..5].try_into().unwrap()), 888);
        assert_eq!(u32::from_le_bytes(c[5..9].try_into().unwrap()), 1920);
        assert_eq!(&c[9..], &[1, 2, 3]);

        let f = encode_frame(true, 77, &[9, 8]);
        assert_eq!(&f[..2], &[MSG_FRAME, 1]);
        assert_eq!(u32::from_le_bytes(f[2..6].try_into().unwrap()), 77);
        assert_eq!(&f[6..], &[9, 8]);
    }
}
