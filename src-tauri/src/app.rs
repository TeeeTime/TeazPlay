//! Tauri application wiring: state, tray icon, windows, commands and receiver lifecycle.

use crate::airplay::{Access, EventSink, Receiver, ReceiverConfig};
use crate::identity::Identity;
use crate::settings::{AccessMode, Settings, SettingsStore};
use crate::updater;
use crate::viewer::{ViewerHub, VIEWER_LABEL};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent,
    Wry,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

pub const SETTINGS_LABEL: &str = "settings";
const AUTOSTART_ARG: &str = "--autostart";

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiverStatus {
    pub running: bool,
    pub port: Option<u16>,
    pub error: Option<String>,
    pub client: Option<String>,
    /// Receiver settings were changed during a session and apply once it ends.
    pub pending_changes: bool,
}

struct TrayItems {
    status: MenuItem<Wry>,
    disconnect: MenuItem<Wry>,
}

pub struct AppState {
    settings: SettingsStore,
    identity: Identity,
    receiver: tokio::sync::Mutex<Option<Receiver>>,
    hub: Arc<ViewerHub>,
    status: Mutex<ReceiverStatus>,
    tray: Mutex<Option<TrayItems>>,
    /// The settings the running receiver was started with.
    applied: Mutex<Option<Settings>>,
}

fn applied_settings(state: &AppState) -> Option<Settings> {
    state
        .applied
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn settings(app: &AppHandle) -> Settings {
    app.state::<AppState>().settings.get()
}

fn status(app: &AppHandle) -> ReceiverStatus {
    app.state::<AppState>()
        .status
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn update_status(app: &AppHandle, f: impl FnOnce(&mut ReceiverStatus)) {
    let state = app.state::<AppState>();
    let snapshot = {
        let mut st = state.status.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut st);
        st.clone()
    };
    let name = applied_settings(&state)
        .unwrap_or_else(|| state.settings.get())
        .receiver_name;
    if let Some(tray) = state
        .tray
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        let text = match (&snapshot.client, &snapshot.error) {
            (Some(client), _) => format!("Mirroring: {client}"),
            (None, Some(_)) => "Receiver error – open settings".to_string(),
            (None, None) if snapshot.running => format!("Ready as \"{name}\""),
            _ => "Starting…".to_string(),
        };
        let _ = tray.status.set_text(text);
        let _ = tray.disconnect.set_enabled(snapshot.client.is_some());
    }
    let _ = app.emit("status-changed", snapshot);
}

/// Called by the viewer hub when a device connects or disconnects.
pub fn on_session_changed(app: &AppHandle, client: Option<String>) {
    let ended = client.is_none();
    let pending = status(app).pending_changes;
    update_status(app, |s| s.client = client);
    if ended && pending {
        log::info!("session ended, applying pending receiver settings");
        let app = app.clone();
        tauri::async_runtime::spawn(async move { restart_receiver(&app).await });
    }
}

fn receiver_config(state: &AppState) -> ReceiverConfig {
    let s = state.settings.get();
    let (width, height) = s.resolution.dimensions();
    ReceiverConfig {
        name: s.receiver_name.clone(),
        device_id: state.identity.device_id.clone(),
        pi: state.identity.pi.clone(),
        signing_key: state.identity.signing_key.clone(),
        access: match s.access_mode {
            AccessMode::Open => Access::Open,
            AccessMode::OnscreenCode => Access::OnscreenCode,
            AccessMode::Password => Access::Password(s.password.clone()),
        },
        width,
        height,
        max_fps: s.max_fps,
    }
}

/// (Re)starts the AirPlay receiver with the current settings.
pub async fn restart_receiver(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut guard = state.receiver.lock().await;
    if let Some(old) = guard.take() {
        old.stop().await;
    }
    *state.applied.lock().unwrap_or_else(|e| e.into_inner()) = Some(state.settings.get());
    update_status(app, |s| s.pending_changes = false);
    let sink: Arc<dyn EventSink> = state.hub.clone();
    match Receiver::start(receiver_config(&state), sink).await {
        Ok(receiver) => {
            let port = receiver.port();
            *guard = Some(receiver);
            update_status(app, |s| {
                s.running = true;
                s.port = Some(port);
                s.error = None;
            });
        }
        Err(e) => {
            log::error!("failed to start receiver: {e:#}");
            update_status(app, |s| {
                s.running = false;
                s.port = None;
                s.error = Some(format!("{e:#}"));
            });
        }
    }
}

async fn disconnect_active(app: &AppHandle) {
    if let Some(r) = app.state::<AppState>().receiver.lock().await.as_ref() {
        r.disconnect();
    }
}

/// Width of the settings window, which can only be resized vertically.
const SETTINGS_WIDTH: f64 = 560.0;

pub fn show_settings(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(SETTINGS_LABEL) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let result =
        WebviewWindowBuilder::new(app, SETTINGS_LABEL, WebviewUrl::App("settings.html".into()))
            .title("TeazPlay Settings")
            .inner_size(SETTINGS_WIDTH, 760.0)
            // Fixed width, resizable height only. Maximizing would stretch it, so it's off.
            .min_inner_size(SETTINGS_WIDTH, 480.0)
            .max_inner_size(SETTINGS_WIDTH, 10_000.0)
            .maximizable(false)
            .theme(Some(tauri::Theme::Dark))
            .background_color(tauri::window::Color(0x15, 0x17, 0x1c, 255))
            .center()
            .focused(true)
            .build();
    if let Err(e) = result {
        log::error!("failed to open settings window: {e}");
    }
}

fn create_tray(app: &AppHandle) -> tauri::Result<TrayItems> {
    let status = MenuItem::with_id(app, "status", "Starting…", false, None::<&str>)?;
    let disconnect =
        MenuItem::with_id(app, "disconnect", "Disconnect device", false, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
    let updates = MenuItem::with_id(app, "updates", "Check for updates…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit TeazPlay", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &status,
            &PredefinedMenuItem::separator(app)?,
            &disconnect,
            &settings,
            &updates,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("TeazPlay – AirPlay receiver")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "disconnect" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move { disconnect_active(&app).await });
            }
            "settings" => show_settings(app),
            "updates" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move { updater::check(&app, true).await });
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_settings(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(TrayItems { status, disconnect })
}

// ---------------------------------------------------------------------------------------------
// Commands

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsView {
    settings: Settings,
    status: ReceiverStatus,
    version: String,
    device_id: String,
}

fn settings_view(app: &AppHandle) -> SettingsView {
    let state = app.state::<AppState>();
    SettingsView {
        settings: state.settings.get(),
        status: status(app),
        version: app.package_info().version.to_string(),
        device_id: state.identity.device_id.clone(),
    }
}

#[tauri::command]
fn get_settings(app: AppHandle) -> SettingsView {
    settings_view(&app)
}

#[tauri::command]
async fn save_settings(app: AppHandle, settings: Settings) -> Result<SettingsView, String> {
    let mut new = settings;
    new.validate()?;
    let state = app.state::<AppState>();
    let old = state.settings.get();

    if new.autostart != old.autostart {
        let launcher = app.autolaunch();
        let result = if new.autostart {
            launcher.enable()
        } else {
            launcher.disable()
        };
        result.map_err(|e| format!("Could not change the autostart setting: {e}"))?;
    }

    state
        .settings
        .set(new.clone())
        .map_err(|e| format!("Could not save settings: {e}"))?;

    if new.audio_device != old.audio_device {
        state.hub.switch_audio_device(new.audio_device.clone());
    }

    // Receiver settings (name, access, video) need a restart, which would cut off a device
    // that is mirroring right now. Those changes wait until the session ends.
    let needs_restart =
        applied_settings(&state).is_some_and(|applied| new.receiver_changed(&applied));
    if needs_restart && state.hub.client_name().is_none() {
        restart_receiver(&app).await;
    } else {
        update_status(&app, |s| s.pending_changes = needs_restart);
    }
    Ok(settings_view(&app))
}

#[tauri::command]
async fn list_audio_devices() -> Vec<crate::audio_out::OutputDevice> {
    // Device enumeration uses COM; keep it off the UI thread.
    tauri::async_runtime::spawn_blocking(crate::audio_out::list_devices)
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn check_for_updates(app: AppHandle) {
    updater::check(&app, true).await;
}

#[tauri::command]
async fn disconnect_device(app: AppHandle) {
    disconnect_active(&app).await;
}

#[tauri::command]
fn viewer_attach(
    state: State<'_, AppState>,
    channel: Channel<InvokeResponseBody>,
) -> Option<String> {
    state.hub.attach(channel);
    state.hub.client_name()
}

#[tauri::command]
fn get_access_code(state: State<'_, AppState>) -> Option<String> {
    state.hub.access_code()
}

// ---------------------------------------------------------------------------------------------

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show_settings(app);
        }))
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .level_for(
                    "teazplay",
                    if cfg!(debug_assertions) {
                        log::LevelFilter::Debug
                    } else {
                        log::LevelFilter::Info
                    },
                )
                .level_for("mdns_sd", log::LevelFilter::Warn)
                .max_file_size(2_000_000)
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_ARG]),
        ))
        .setup(|app| {
            let handle = app.handle().clone();
            let config_dir = app.path().app_config_dir()?;
            std::fs::create_dir_all(&config_dir)?;
            let first_run = !SettingsStore::file_path(&config_dir).exists();
            let settings = SettingsStore::load(&config_dir);
            let identity = Identity::load_or_create(&config_dir)?;

            // Keep the stored autostart flag in sync with the actual registry state.
            if let Ok(enabled) = handle.autolaunch().is_enabled() {
                let mut s = settings.get();
                if s.autostart != enabled {
                    s.autostart = enabled;
                    let _ = settings.set(s);
                }
            }

            app.manage(AppState {
                settings,
                identity,
                receiver: tokio::sync::Mutex::new(None),
                hub: Arc::new(ViewerHub::new(handle.clone())),
                status: Mutex::new(ReceiverStatus::default()),
                tray: Mutex::new(None),
                applied: Mutex::new(None),
            });

            let tray = create_tray(&handle)?;
            *app.state::<AppState>()
                .tray
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(tray);

            let autostarted = std::env::args().any(|a| a == AUTOSTART_ARG);
            if first_run || !autostarted {
                show_settings(&handle);
            }

            let h = handle.clone();
            tauri::async_runtime::spawn(async move { restart_receiver(&h).await });
            updater::spawn_background(handle);
            Ok(())
        })
        .on_window_event(|window, event| match (window.label(), event) {
            (SETTINGS_LABEL, WindowEvent::CloseRequested { api, .. }) => {
                // Keep running in the tray.
                api.prevent_close();
                let _ = window.hide();
            }
            (VIEWER_LABEL, WindowEvent::CloseRequested { .. }) => {
                // The user closed the mirrored screen: disconnect the device, like a TV would.
                let app = window.app_handle().clone();
                tauri::async_runtime::spawn(async move { disconnect_active(&app).await });
            }
            (VIEWER_LABEL, WindowEvent::Destroyed) => {
                window.app_handle().state::<AppState>().hub.detach();
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            check_for_updates,
            list_audio_devices,
            disconnect_device,
            viewer_attach,
            get_access_code
        ])
        .build(tauri::generate_context!())
        .expect("error while building TeazPlay")
        .run(|app, event| {
            match event {
                // Closing the last window keeps the receiver running in the tray;
                // only "Quit" (explicit exit code) ends the app.
                RunEvent::ExitRequested { api, code, .. } if code.is_none() => api.prevent_exit(),
                RunEvent::Exit => {
                    // Send mDNS goodbye packets so devices drop the receiver immediately.
                    let state = app.state::<AppState>();
                    let receiver = tauri::async_runtime::block_on(async {
                        state.receiver.lock().await.take()
                    });
                    if let Some(receiver) = receiver {
                        tauri::async_runtime::block_on(receiver.stop());
                    }
                }
                _ => {}
            }
        });
}
