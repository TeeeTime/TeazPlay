//! Update checks against GitHub Releases (`latest.json`), with a confirmation prompt.

use crate::app;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::UpdaterExt;

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

static CHECK_RUNNING: AtomicBool = AtomicBool::new(false);

/// Periodically checks for updates while "Check for updates automatically" is enabled.
pub fn spawn_background(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            if app::settings(&app).auto_update {
                check(&app, false).await;
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

async fn ask(app: &AppHandle, title: &str, message: String, ok: &str, cancel: &str) -> bool {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(message)
        .title(title)
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            ok.into(),
            cancel.into(),
        ))
        .show(move |answer| {
            let _ = tx.send(answer);
        });
    rx.await.unwrap_or(false)
}

fn inform(app: &AppHandle, message: String, kind: MessageDialogKind) {
    app.dialog()
        .message(message)
        .title("TeazPlay updates")
        .kind(kind)
        .show(|_| {});
}

/// Checks for an update. `interactive` = triggered by the user (shows "up to date"/errors).
pub async fn check(app: &AppHandle, interactive: bool) {
    if CHECK_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let result = run_check(app, interactive).await;
    CHECK_RUNNING.store(false, Ordering::SeqCst);
    if let Err(e) = result {
        log::warn!("update check failed: {e}");
        if interactive {
            inform(
                app,
                format!("Could not check for updates:\n{e}"),
                MessageDialogKind::Error,
            );
        }
    }
}

async fn run_check(app: &AppHandle, interactive: bool) -> Result<(), String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| e.to_string())? else {
        log::info!("no update available");
        if interactive {
            inform(
                app,
                format!("TeazPlay {} is up to date.", app.package_info().version),
                MessageDialogKind::Info,
            );
        }
        return Ok(());
    };

    let notes = update
        .body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("\n\nWhat's new:\n{s}"))
        .unwrap_or_default();
    let message = format!(
        "TeazPlay {} is available (you have {}).{notes}\n\nInstall now? TeazPlay will restart and any active mirroring session will be disconnected.",
        update.version, update.current_version
    );
    if !ask(app, "Update available", message, "Install now", "Later").await {
        return Ok(());
    }

    log::info!("installing update {}", update.version);
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|e| e.to_string())?;
    app.restart();
}
