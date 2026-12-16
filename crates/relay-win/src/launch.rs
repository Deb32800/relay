//! Open anything directly: URLs, files, folders, settings pages and apps by
//! name (desktop and Store apps, from the Start menu's own list).

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::OnceCell;

#[derive(Deserialize, Clone, Debug)]
struct StartApp {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "AppID")]
    app_id: String,
}

static START_APPS: OnceCell<Vec<StartApp>> = OnceCell::const_new();

/// Load the Start menu app list in the background so the first `open` is instant.
pub fn warm_up() {
    tokio::spawn(async {
        let _ = start_apps().await;
    });
}

async fn start_apps() -> &'static [StartApp] {
    START_APPS
        .get_or_init(|| async {
            let out = powershell_raw("Get-StartApps | Select-Object Name,AppID | ConvertTo-Json -Compress").await;
            out.ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
        })
        .await
}

fn norm(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn looks_like_url(s: &str) -> bool {
    s.contains("://") || s.starts_with("www.") || {
        let host = s.split('/').next().unwrap_or("");
        const FILE_EXT: &[&str] =
            &["txt", "pdf", "docx", "xlsx", "pptx", "csv", "png", "jpg", "jpeg", "exe", "zip", "json", "md"];
        !host.contains(' ')
            && host.contains('.')
            && host.rsplit('.').next().is_some_and(|tld| {
                (2..=6).contains(&tld.len())
                    && tld.chars().all(|c| c.is_ascii_alphabetic())
                    && !FILE_EXT.contains(&tld.to_lowercase().as_str())
            })
    }
}

/// Settings pages and built-ins that are not in the Start menu list under the names people use.
fn alias(s: &str) -> Option<&'static str> {
    Some(match norm(s).as_str() {
        "settings" => "ms-settings:",
        "wifi" | "wifisettings" => "ms-settings:network-wifi",
        "bluetooth" => "ms-settings:bluetooth",
        "display" | "displaysettings" => "ms-settings:display",
        "sound" | "soundsettings" => "ms-settings:sound",
        "windowsupdate" | "updates" => "ms-settings:windowsupdate",
        "apps" | "installedapps" => "ms-settings:appsfeatures",
        "taskmanager" => "taskmgr",
        "explorer" | "fileexplorer" | "files" => "explorer",
        "cmd" | "commandprompt" => "cmd",
        "terminal" => "wt",
        "controlpanel" => "control",
        "downloads" => "shell:Downloads",
        "documents" => "shell:Personal",
        "desktop" => "shell:Desktop",
        _ => return None,
    })
}

pub async fn open(what: &str) -> Result<()> {
    let what = what.trim();
    if what.is_empty() {
        bail!("nothing to open");
    }
    let target: String = if let Some(a) = alias(what) {
        a.into()
    } else if looks_like_url(what) && !std::path::Path::new(what).exists() {
        if what.contains("://") {
            what.into()
        } else {
            format!("https://{what}")
        }
    } else if std::path::Path::new(what).exists() || what.contains(':') {
        what.into()
    } else {
        // An app by name: best match in the Start menu list.
        let want = norm(what);
        let apps = start_apps().await;
        let best = apps
            .iter()
            .filter_map(|a| {
                let n = norm(&a.name);
                let rank = if n == want {
                    0
                } else if n.starts_with(&want) {
                    1
                } else if n.contains(&want) {
                    2
                } else {
                    return None;
                };
                Some((rank, n.len(), a))
            })
            .min_by_key(|(r, l, _)| (*r, *l))
            .map(|(_, _, a)| a.clone());
        match best {
            Some(a) => format!("shell:AppsFolder\\{}", a.app_id),
            None => what.into(), // registered names like chrome, msedge, notepad, excel
        }
    };
    shell_execute(&target)
}

fn shell_execute(target: &str) -> Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (file, args) = if target.starts_with("shell:AppsFolder") {
        ("explorer.exe".to_string(), target.to_string())
    } else {
        (target.to_string(), String::new())
    };
    let r = unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &HSTRING::from(file.as_str()),
            &HSTRING::from(args.as_str()),
            None,
            SW_SHOWNORMAL,
        )
    };
    if (r.0 as isize) <= 32 {
        bail!("Windows could not open {target:?}");
    }
    Ok(())
}

async fn powershell_raw(command: &str) -> Result<String> {
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", command]);
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| anyhow!("command timed out after 60 s"))?
        .context("could not start PowerShell")?;
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        s.push_str("\n[stderr] ");
        s.push_str(err.trim());
    }
    Ok(s)
}

/// Run a PowerShell command (already approved by the user) and return its output.
pub async fn powershell(command: &str) -> Result<String> {
    let out = powershell_raw(command).await?;
    Ok(if out.trim().is_empty() { "(no output)".into() } else { out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(looks_like_url("news.ycombinator.com"));
        assert!(looks_like_url("https://x.com/a"));
        assert!(looks_like_url("github.com/rust-lang"));
        assert!(!looks_like_url("notepad"));
        assert!(!looks_like_url("Visual Studio Code"));
        assert!(!looks_like_url("report.final v2"));
    }
}
