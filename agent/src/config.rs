use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize, Debug, Clone)]
#[serde(default)]
pub struct Config {
    pub broker_host: String,
    pub broker_port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// Must match the topic prefix configured in the Home Assistant integration.
    pub topic_prefix: String,
    /// UEFI boot entry to use for Linux: 4 hex digits ("0003") or part of its
    /// description (case-insensitive).
    pub linux_entry: String,
    /// UEFI boot entry to use for Windows, same format as `linux_entry`.
    pub windows_entry: String,
    pub keepalive: u16,
    /// Boot loader (Limine) menu entries to select one-shot. Normally learned
    /// automatically: each agent publishes the entry it was booted from.
    pub loader_linux_entry: Option<String>,
    pub loader_windows_entry: Option<String>,
    /// Put the Limine entry back at the front of BootOrder at agent start
    /// (Windows updates like to move Windows Boot Manager first).
    pub keep_limine_first: bool,
    /// Check GitHub releases every few hours and update automatically.
    pub auto_update: bool,
    /// GitHub repo ("owner/name") whose releases are installed.
    pub update_repo: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            broker_host: "homeassistant.local".into(),
            broker_port: 1883,
            username: None,
            password: None,
            topic_prefix: "tinyagent/pc".into(),
            linux_entry: "Limine".into(),
            windows_entry: "Windows Boot Manager".into(),
            keepalive: 30,
            loader_linux_entry: None,
            loader_windows_entry: None,
            keep_limine_first: true,
            auto_update: true,
            update_repo: "czubamich/hass_uagent".into(),
        }
    }
}

pub const TEMPLATE: &str = r#"# TinyAgent configuration
broker_host = "192.168.1.10"
broker_port = 1883
username = "tinyagent"
password = "change-me"

# Must match the "Topic prefix" set in the Home Assistant integration.
topic_prefix = "tinyagent/pc"

# UEFI boot entries ("tinyagent list-boot" shows them).
# Either 4 hex digits like "0003" or part of the entry description.
# linux_entry is the boot loader (Limine) that starts Linux.
linux_entry = "Limine"
windows_entry = "Windows Boot Manager"

# With Limine's Boot Loader Interface, both targets boot through Limine and its
# menu entry is picked one-shot, so remember_last_entry keeps working for
# normal power-ons. Entries are learned automatically; override if needed:
# loader_linux_entry = "CachyOS.linux-cachyos"
# loader_windows_entry = "Windows"

# Put Limine back first in the UEFI boot order if something (e.g. a Windows
# update) moved Windows Boot Manager in front of it.
keep_limine_first = true

keepalive = 30

# Install new GitHub releases automatically (checked 2 min after start, then
# every 6 h). `tinyagent update` updates manually.
auto_update = true
# update_repo = "czubamich/hass_uagent"
"#;

pub fn default_path() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
        PathBuf::from(base).join("tinyagent").join("tinyagent.toml")
    } else {
        PathBuf::from("/etc/tinyagent.toml")
    }
}

pub fn load(path: &PathBuf) -> Result<Config, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read config {}: {e}", path.display()))?;
    let mut cfg: Config =
        toml::from_str(&text).map_err(|e| format!("invalid config {}: {e}", path.display()))?;
    cfg.topic_prefix = cfg.topic_prefix.trim_end_matches('/').to_string();
    if cfg.username.as_deref() == Some("") {
        cfg.username = None;
    }
    if cfg.password.as_deref() == Some("") {
        cfg.password = None;
    }
    for v in [&mut cfg.loader_linux_entry, &mut cfg.loader_windows_entry] {
        if v.as_deref().is_some_and(|s| s.trim().is_empty()) {
            *v = None;
        }
    }
    Ok(cfg)
}

/// Writes the template config if none exists yet. Returns true if written.
pub fn write_template(path: &PathBuf) -> std::io::Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, TEMPLATE)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(true)
}
