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

    // Prefer the release notes on GitHub (they can be edited after publishing); fall back
    // to the notes baked into latest.json.
    let raw_notes = match fetch_release_notes(update.download_url.as_str(), &update.version).await {
        Ok(body) => Some(body),
        Err(e) => {
            log::warn!("could not fetch release notes: {e}");
            update.body.clone()
        }
    };
    let notes = raw_notes
        .as_deref()
        .map(notes_to_plain_text)
        .filter(|s| !s.is_empty())
        .map(|s| format!("What's new:\n{s}\n\n"))
        .unwrap_or_default();
    let message = format!(
        "TeazPlay {} is available.\n\n{notes}TeazPlay will restart to install it.",
        update.version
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

const NOTES_TIMEOUT: Duration = Duration::from_secs(5);
const NOTES_MAX_LINES: usize = 20;
const NOTES_MAX_CHARS: usize = 1200;

/// Fetches the GitHub release body for `version`. The repository is taken from the
/// installer URL (`https://github.com/{owner}/{repo}/releases/download/...`).
async fn fetch_release_notes(download_url: &str, version: &str) -> Result<String, String> {
    let rest = download_url
        .strip_prefix("https://github.com/")
        .ok_or("download URL is not on github.com")?;
    let mut parts = rest.split('/');
    let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
        return Err("cannot determine repository from download URL".into());
    };
    let api = format!("https://api.github.com/repos/{owner}/{repo}/releases/tags/v{version}");

    let client = reqwest::Client::builder()
        .timeout(NOTES_TIMEOUT)
        .user_agent(concat!("TeazPlay/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let bytes = client
        .get(&api)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    Ok(json["body"].as_str().unwrap_or_default().to_owned())
}

/// Turns GitHub-flavoured Markdown release notes into plain text for a native dialog:
/// drops images, HTML, code fences, rules, the installer boilerplate and the
/// "Full Changelog" line; unwraps links and emphasis; and truncates long notes.
fn notes_to_plain_text(markdown: &str) -> String {
    let text = strip_html(markdown);
    let mut lines: Vec<String> = Vec::new();
    let mut after_heading = false;
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.starts_with("```")
            || trimmed.starts_with("~~~")
            || is_rule(trimmed)
            || lower.contains("full changelog")
            || lower.contains("existing installations will offer this update")
            || (lower.starts_with("download ") && lower.contains("setup.exe"))
        {
            continue;
        }

        let indent = line.len() - line.trim_start().len();
        let mut content = trimmed;
        let mut prefix = String::new();
        let is_heading = content.starts_with('#');
        if let Some(h) = content.strip_prefix('#') {
            content = h.trim_start_matches('#').trim();
        } else if let Some(item) = ["- ", "* ", "+ "]
            .iter()
            .find_map(|m| content.strip_prefix(m))
        {
            prefix = format!("{}• ", " ".repeat(indent.min(8)));
            content = item.trim_start_matches("[ ] ").trim_start_matches("[x] ");
        } else if let Some(q) = content.strip_prefix('>') {
            content = q.trim();
        }

        let cleaned = clean_inline(content);
        if cleaned.trim().is_empty() {
            if !prefix.is_empty() {
                continue; // a bullet that only held an image
            }
            if after_heading || lines.last().is_none_or(|l| l.is_empty()) {
                continue;
            }
            lines.push(String::new());
        } else {
            lines.push(format!("{prefix}{}", cleaned.trim()));
            after_heading = is_heading;
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }

    let mut out = String::new();
    let mut truncated = false;
    for (i, line) in lines.iter().enumerate() {
        if i >= NOTES_MAX_LINES || out.chars().count() + line.chars().count() > NOTES_MAX_CHARS {
            truncated = true;
            break;
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    if truncated {
        out.push_str("\n…");
    }
    out
}

fn is_rule(line: &str) -> bool {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && ['-', '*', '_']
            .iter()
            .any(|&c| compact.chars().all(|x| x == c))
}

/// Removes HTML comments and tags (keeping their inner text).
fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        if let Some(body) = after.strip_prefix("<!--") {
            rest = body.find("-->").map_or("", |end| &body[end + 3..]);
        } else if after[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/') {
            rest = after.find('>').map_or("", |end| &after[end + 1..]);
        } else {
            out.push('<');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Drops images and bare URLs, turns `[text](url)` into `text`, removes emphasis/code
/// markers, and shortens GitHub's "in https://github.com/.../pull/12" to "(#12)".
fn clean_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        let image = rest.find("![");
        let link = rest.find('[');
        let url = rest.find("https://").or_else(|| rest.find("http://"));
        let next = [image, link, url].into_iter().flatten().min();
        let Some(pos) = next else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        let at = &rest[pos..];

        if image == Some(pos) {
            rest = skip_link(&at[1..]).map_or(&at[2..], |(_, r)| r);
        } else if link == Some(pos) {
            match skip_link(at) {
                Some((text, r)) => {
                    out.push_str(text);
                    rest = r;
                }
                None => {
                    out.push('[');
                    rest = &at[1..];
                }
            }
        } else {
            let end = at.find(char::is_whitespace).unwrap_or(at.len());
            let link_url = at[..end].trim_end_matches(['.', ',', ')']);
            let consumed = link_url.len();
            if let Some(n) = link_url.rsplit_once("/pull/").map(|(_, n)| n) {
                if out.ends_with(" in ") {
                    out.truncate(out.len() - 4);
                }
                out.push_str(&format!(" (#{n})"));
            } else if out.ends_with(" in ") {
                out.truncate(out.len() - 4);
            }
            rest = &at[consumed..];
        }
    }
    let out = out.replace("**", "").replace("__", "").replace('`', "");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses `[text](url)` at the start of `s`; returns the text and what follows.
fn skip_link(s: &str) -> Option<(&str, &str)> {
    let close = s.find("](")?;
    let text = &s[1..close];
    if text.contains('\n') {
        return None;
    }
    let after = &s[close + 2..];
    let end = after.find(')')?;
    Some((text, &after[end + 1..]))
}

#[cfg(test)]
mod tests {
    use super::notes_to_plain_text;

    #[test]
    fn cleans_github_release_notes() {
        let md = "Download **TeazPlay_0.2.0_x64-setup.exe** below and run it.\n\
Existing installations will offer this update automatically.\n\n\
## What's Changed\n\
<!-- hidden -->\n\
![screenshot](https://example.com/a.png)\n\
<img src=\"x.png\" width=\"200\">\n\
- Dark theme for the **settings** window by @someone in https://github.com/o/r/pull/14\n\
* Fixed [audio drift](https://github.com/o/r/issues/3) with `AAC-ELD`\n\
---\n\
**Full Changelog**: https://github.com/o/r/compare/v0.1.0...v0.2.0\n";
        assert_eq!(
            notes_to_plain_text(md),
            "What's Changed\n\
• Dark theme for the settings window by @someone (#14)\n\
• Fixed audio drift with AAC-ELD"
        );
    }

    #[test]
    fn handles_nested_bullets_and_html_images() {
        let md = "Full release of TeazPlay, an Apple AirPlay receiver app for Windows.\r\n\r\n\
- UI\r\n  - Complete UI redesign\r\n  - Minor fixes and improvements to the UI\r\n\r\n\
<img width=\"562\" height=\"971\" alt=\"grafik\" src=\"https://github.com/user-attachments/assets/x\" /> \r\n\
<img width=\"400\" alt=\"grafik\" src=\"https://github.com/user-attachments/assets/y\" />\r\n\r\n\r\n \r\n";
        assert_eq!(
            notes_to_plain_text(md),
            "Full release of TeazPlay, an Apple AirPlay receiver app for Windows.\n\n\
• UI\n  • Complete UI redesign\n  • Minor fixes and improvements to the UI"
        );
    }

    #[test]
    fn truncates_long_notes() {
        let md = (0..50).map(|i| format!("- item {i}\n")).collect::<String>();
        let out = notes_to_plain_text(&md);
        assert!(out.ends_with('…'));
        assert!(out.lines().count() <= 21);
    }
}
