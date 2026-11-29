//! Main loop: stay connected to the broker, report which OS is running and
//! act on the boot-target flag and commands set by Home Assistant.
//!
//! Topics (prefix = `topic_prefix` from config):
//!   {prefix}/{os}/availability  "online" / "offline"   retained, LWT
//!   {prefix}/{os}/state         {"os","boot_time","version"} retained
//!   {prefix}/pending_boot       {"target":"linux|windows","expires":unix} retained, set by HA
//!   {prefix}/command            "shutdown"            not retained, set by HA

use crate::config::Config;
use crate::mqtt::{Client, Options, Will};
use crate::{efi, log, platform, update};
use serde::Deserialize;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

/// When set, BootNext writes and reboot/poweroff are only logged.
pub static DRY_RUN: AtomicBool = AtomicBool::new(false);

fn dry() -> bool {
    DRY_RUN.load(Ordering::SeqCst)
}
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Deserialize)]
struct Pending {
    target: String,
    expires: Option<u64>,
}

enum Action {
    None,
    Reboot,
    Poweroff,
}

struct Topics {
    availability: String,
    state: String,
    pending: String,
    command: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn stopping() -> bool {
    platform::STOP.load(Ordering::SeqCst)
}

fn sleep_unless_stopping(d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end && !stopping() {
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn run(cfg: &Config) {
    let os = platform::OS_NAME;
    let p = &cfg.topic_prefix;
    let t = Topics {
        availability: format!("{p}/{os}/availability"),
        state: format!("{p}/{os}/state"),
        pending: format!("{p}/pending_boot"),
        command: format!("{p}/command"),
    };
    let opts = Options {
        host: cfg.broker_host.clone(),
        port: cfg.broker_port,
        client_id: format!("tinyagent-{os}-{}", p.replace('/', "-")),
        username: cfg.username.clone(),
        password: cfg.password.clone(),
        keepalive: cfg.keepalive,
        will: Some(Will { topic: t.availability.clone(), payload: b"offline".to_vec(), retain: true }),
    };
    platform::cleanup_after_update();
    if cfg.auto_update {
        let repo = cfg.update_repo.clone();
        std::thread::spawn(move || auto_update_loop(&repo));
    }
    log!("tinyagent {} ({os}) starting, broker {}:{}", env!("CARGO_PKG_VERSION"), cfg.broker_host, cfg.broker_port);

    let mut backoff = Duration::from_millis(250);
    let mut last_err = String::new();
    while !stopping() {
        let mut c = match Client::connect(&opts) {
            Ok(c) => c,
            Err(e) => {
                let msg = e.to_string();
                if msg != last_err {
                    log!("broker connect failed: {msg} (retrying)");
                    last_err = msg;
                }
                sleep_unless_stopping(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(5));
                continue;
            }
        };
        log!("connected to broker");
        backoff = Duration::from_millis(250);
        last_err.clear();

        match session(&mut c, cfg, &t) {
            Ok(action) => {
                let _ = c.publish(&t.availability, b"offline", true);
                c.disconnect();
                if dry() && !matches!(action, Action::None) {
                    log!("dry-run: would {}, reconnecting instead",
                        if matches!(action, Action::Reboot) { "reboot" } else { "power off" });
                    continue;
                }
                let r = match action {
                    Action::Reboot => platform::reboot(),
                    Action::Poweroff => platform::poweroff(),
                    Action::None => Ok(()),
                };
                if let Err(e) = r {
                    log!("power action failed: {e}");
                    continue; // stay connected and keep reporting
                }
                if !matches!(action, Action::None) {
                    // Wait for the OS to stop us.
                    while !stopping() {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
                break;
            }
            Err(e) => log!("connection lost: {e}"),
        }
    }
    log!("stopped");
}

fn session(c: &mut Client, cfg: &Config, t: &Topics) -> io::Result<Action> {
    let state = serde_json::json!({
        "os": platform::OS_NAME,
        "boot_time": platform::boot_time(),
        "version": env!("CARGO_PKG_VERSION"),
    });
    c.publish(&t.availability, b"online", true)?;
    c.publish(&t.state, state.to_string().as_bytes(), true)?;
    c.subscribe(&[&t.pending, &t.command])?;

    while !stopping() {
        let Some(msg) = c.poll()? else { continue };
        if msg.topic == t.pending {
            if msg.payload.is_empty() {
                continue; // flag cleared
            }
            let action = handle_pending(c, cfg, t, &msg.payload)?;
            if !matches!(action, Action::None) {
                return Ok(action);
            }
        } else if msg.topic == t.command {
            match String::from_utf8_lossy(&msg.payload).trim() {
                "shutdown" => {
                    log!("shutdown requested");
                    return Ok(Action::Poweroff);
                }
                other => log!("unknown command: {other}"),
            }
        }
    }
    Ok(Action::None)
}

fn handle_pending(c: &mut Client, cfg: &Config, t: &Topics, payload: &[u8]) -> io::Result<Action> {
    // The flag is one-shot: whatever happens next, clear it so a failure can
    // never turn into a reboot loop.
    c.publish(&t.pending, b"", true)?;

    let p: Pending = match serde_json::from_slice(payload) {
        Ok(p) => p,
        Err(e) => {
            log!("ignoring malformed pending_boot: {e}");
            return Ok(Action::None);
        }
    };
    if p.expires.is_some_and(|e| e < now()) {
        log!("ignoring expired pending_boot (target {})", p.target);
        return Ok(Action::None);
    }
    if p.target == platform::OS_NAME {
        log!("pending_boot target is the running OS, nothing to do");
        return Ok(Action::None);
    }
    let spec = match p.target.as_str() {
        "linux" => &cfg.linux_entry,
        "windows" => &cfg.windows_entry,
        other => {
            log!("ignoring pending_boot with unknown target {other}");
            return Ok(Action::None);
        }
    };
    if dry() {
        log!("dry-run: would set BootNext to \"{spec}\" ({})", p.target);
        return Ok(Action::Reboot);
    }
    let entry = match efi::resolve(spec).and_then(|n| efi::set_boot_next(n).map(|_| n)) {
        Ok(n) => n,
        Err(e) => {
            log!("cannot set BootNext for {}: {e}", p.target);
            return Ok(Action::None);
        }
    };
    log!("BootNext set to {entry:04X} ({}), rebooting", p.target);
    Ok(Action::Reboot)
}


const FIRST_CHECK: Duration = Duration::from_secs(120);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

/// Background check; on success restarts the service, which stops this
/// process through the normal shutdown path (offline is published).
fn auto_update_loop(repo: &str) {
    sleep_unless_stopping(FIRST_CHECK);
    while !stopping() {
        match update::update(repo, dry()) {
            Ok(update::Outcome::Updated(tag)) => {
                log!("auto-update: installed {tag}, restarting service");
                match platform::restart_service() {
                    Ok(true) => return,
                    Ok(false) => log!("auto-update: service not running, new version starts next time"),
                    Err(e) => log!("auto-update: restart failed: {e}"),
                }
            }
            Ok(update::Outcome::Available(tag)) => log!("dry-run: update {tag} available"),
            Ok(update::Outcome::UpToDate(_)) => {}
            Err(e) => log!("auto-update: check failed: {e}"),
        }
        sleep_unless_stopping(CHECK_EVERY);
    }
}
