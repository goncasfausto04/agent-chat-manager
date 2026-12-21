//! Update from GitHub Releases, and add the app to the desktop's app menu.
use crate::history::sha_hex;
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value as V};
use std::{env, fs, io::Read, path::{Path, PathBuf}, process::Command, time::Duration};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "goncasfausto04/agent-chat-manager";
const ASSET: &str = "agent-chat-manager";
pub const APP_ID: &str = "local.ClaudeCodeManager"; // kept from the first version so existing pins keep working
const ICON_SVG: &str = include_str!("../icons/icon.svg");

fn get(url: &str, limit: u64) -> Result<Vec<u8>> {
    let r = ureq::get(url)
        .set("User-Agent", &format!("Agent-Chat-Manager/{VERSION}"))
        .timeout(Duration::from_secs(60))
        .call()
        .map_err(|_| anyhow!("Could not reach GitHub. Check your connection and try again."))?;
    ensure!(r.get_url().starts_with("https://"), "Insecure update connection");
    let mut data = vec![];
    r.into_reader().take(limit + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "The update is unexpectedly large. Cancelled.");
    Ok(data)
}

fn version_key(tag: &str) -> Result<(u64, u64, u64)> {
    let parts: Vec<u64> = tag.trim_start_matches('v').split('.').map(|p| p.parse()).collect::<Result<_, _>>()
        .map_err(|_| anyhow!("Unexpected version {tag}"))?;
    ensure!(parts.len() == 3, "Unexpected version {tag}");
    Ok((parts[0], parts[1], parts[2]))
}

pub fn latest() -> Result<V> {
    let release: V = serde_json::from_slice(&get(&format!("https://api.github.com/repos/{REPO}/releases/latest"), 1 << 20)?)?;
    let tag = release["tag_name"].as_str().unwrap_or("");
    ensure!(release["draft"] != true && release["prerelease"] != true && tag.starts_with('v'), "No stable release found");
    let newer = version_key(tag)? > version_key(VERSION)?;
    let mut info = json!({"current": format!("v{VERSION}"), "latest": tag, "available": newer});
    if newer {
        let digest = release["assets"].as_array().into_iter().flatten()
            .find(|a| a["name"] == ASSET)
            .and_then(|a| a["digest"].as_str())
            .filter(|d| d.len() == 71 && d.starts_with("sha256:"))
            .ok_or_else(|| anyhow!("The download for {tag} isn't ready yet. Try again later."))?;
        info["digest"] = json!(digest);
    }
    Ok(info)
}

/// A build inside a cargo target folder is a development copy, not the installed app.
pub fn is_dev(exe: &Path) -> bool {
    exe.components().any(|c| c.as_os_str() == "target")
}

pub fn install(tag: &str, digest: &str) -> Result<V> {
    let target = env::current_exe()?;
    ensure!(!is_dev(&target), "This is a development build. Update the installed app instead.");
    let info = latest()?;
    ensure!(info["available"] == true && info["latest"] == tag && info["digest"] == digest, "The release changed. Check for updates again.");
    let data = get(&format!("https://github.com/{REPO}/releases/download/{tag}/{ASSET}"), 256 << 20)?;
    ensure!(format!("sha256:{}", sha_hex(&data)) == digest, "The download didn't match its checksum. Update cancelled.");
    ensure!(data.starts_with(b"\x7fELF"), "The download isn't a Linux app. Update cancelled.");
    let name = target.file_name().unwrap().to_string_lossy().to_string();
    let temp = target.with_file_name(format!(".{name}.new"));
    fs::write(&temp, &data)?;
    crate::ops::set_executable(&temp)?;
    fs::copy(&target, target.with_file_name(format!("{name}.previous")))?;
    fs::rename(&temp, &target)?;
    Ok(json!({"installed": tag}))
}

fn home() -> PathBuf {
    env::home_dir().unwrap_or_default()
}
fn icon_name() -> String {
    format!("AgentChatManager{}", &sha_hex(ICON_SVG.as_bytes())[..12])
}

/// Put the app in the menu, pointing at wherever this file lives now, with its icon.
pub fn ensure_installed() {
    let Ok(exe) = env::current_exe() else { return };
    if is_dev(&exe) {
        return;
    }
    let share = home().join(".local/share");
    let icons = share.join("icons/hicolor");
    let icon = icons.join("scalable/apps").join(format!("{}.svg", icon_name()));
    let apps = share.join("applications");
    let desktop = apps.join(format!("{APP_ID}.desktop"));
    let exe = exe.display().to_string().replace('\\', "\\\\").replace('"', "\\\"");
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Agent Chat Manager\nGenericName=Chat & memory manager\n\
         Comment=Browse and clean up Claude Code, Codex, OpenCode and Antigravity chats\n\
         Exec=\"{exe}\"\nIcon={}\nTerminal=false\nStartupNotify=true\nStartupWMClass={APP_ID}\n\
         Categories=Utility;Development;\nKeywords=claude;codex;antigravity;opencode;memory;chats;\n",
        icon_name()
    );
    let mut changed = false;
    // Icons from older versions, and the separate menu entry the Rust preview used to add.
    for old in fs::read_dir(icon.parent().unwrap()).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())) {
        let name = old.file_name().unwrap_or_default().to_string_lossy().to_string();
        if (name.starts_with("AgentChatManager") || name == "local.AgentChatManagerPreview.svg") && old != icon {
            changed |= fs::remove_file(&old).is_ok();
        }
    }
    changed |= fs::remove_file(apps.join("local.AgentChatManagerPreview.desktop")).is_ok();
    if fs::read_to_string(&icon).ok().as_deref() != Some(ICON_SVG) {
        changed |= fs::create_dir_all(icon.parent().unwrap()).and_then(|_| fs::write(&icon, ICON_SVG)).is_ok();
    }
    if fs::read_to_string(&desktop).ok().as_deref() != Some(entry.as_str()) {
        changed |= fs::create_dir_all(&apps).and_then(|_| fs::write(&desktop, &entry)).is_ok();
    }
    if changed {
        let _ = fs::File::open(&icons).and_then(|f| f.set_modified(std::time::SystemTime::now()));
        for cmd in [vec!["update-desktop-database", apps.to_str().unwrap_or("")], vec!["kbuildsycoca6"],
                    vec!["gtk-update-icon-cache", "-q", icons.to_str().unwrap_or("")]] {
            let _ = Command::new(cmd[0]).args(&cmd[1..]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        }
    }
}

pub fn uninstall() {
    let share = home().join(".local/share");
    let _ = fs::remove_file(share.join("applications").join(format!("{APP_ID}.desktop")));
    let _ = fs::remove_file(share.join("icons/hicolor/scalable/apps").join(format!("{}.svg", icon_name())));
    println!("Removed the menu entry. Delete this file to finish. Your trash is in ~/.local/share/claude-manager/trash");
}
