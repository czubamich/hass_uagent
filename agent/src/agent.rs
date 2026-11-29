//! Main loop: stay connected to the broker, report which OS is running and
//! act on the boot-target flag and commands set by Home Assistant.
//!
//! Topics (prefix = `topic_prefix` from config):
//!   {prefix}/{os}/availability  "online" / "offline" (clean stop) / "lost" (LWT)  retained
//!   {prefix}/{os}/state         {"os","boot_time","version"} retained
//!   {prefix}/pending_boot       {"target":"linux|windows"} retained, set by HA; HA clears it
//!                               after a timeout, so the agent never depends on its own clock
//!   {prefix}/command            "shutdown"            not retained, set by HA
//!   {prefix}/{os}/loader_entry  Limine menu entry the OS booted from, retained

use crate::config::Config;
use crate::mqtt::{Client, Options, Will};
use crate::{efi, log, platform, update};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

/// When set, BootNext writes and reboot/poweroff are only logged.
pub static DRY_RUN: AtomicBool = AtomicBool::new(false);

fn dry() -> bool {
    DRY_RUN.load(Ordering::SeqCst)
}
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Pending {
    target: String,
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
    loader_entry: String,
    loader_entries: String,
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
        loader_entry: format!("{p}/{os}/loader_entry"),
        loader_entries: format!("{p}/+/loader_entry"),
    };
    let opts = Options {
        host: cfg.broker_host.clone(),
        port: cfg.broker_port,
        client_id: format!("tinyagent-{os}-{}", p.replace('/', "-")),
        username: cfg.username.clone(),
        password: cfg.password.clone(),
        keepalive: cfg.keepalive,
        // "lost" (not "offline") lets HA tell a crash or hang from a clean stop.
        will: Some(Will { topic: t.availability.clone(), payload: b"lost".to_vec(), retain: true }),
    };
    platform::cleanup_after_update();
    if cfg.keep_limine_first && !dry() {
        keep_limine_first(cfg);
    }
    if cfg.auto_update {
        let repo = cfg.update_repo.clone();
        std::thread::spawn(move || auto_update_loop(&repo));
    }
    log!("tinyagent {} ({os}) starting, broker {}:{}", env!("CARGO_PKG_VERSION"), cfg.broker_host, cfg.broker_port);

    let mut backoff = Duration::from_millis(250);
    let mut last_err = String::new();
    // os -> boot loader entry, as published by the agents.
    let mut known: HashMap<String, String> = HashMap::new();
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

        match session(&mut c, cfg, &t, &mut known) {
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

fn keep_limine_first(cfg: &Config) {
    let Ok(entries) = efi::entries() else { return };
    let Ok(num) = efi::resolve(&cfg.linux_entry) else { return };
    let is_limine = entries
        .iter()
        .any(|e| e.num == num && e.desc.to_lowercase().contains("limine"));
    if !is_limine {
        return;
    }
    match efi::ensure_first_in_boot_order(num) {
        Ok(true) => log!("moved Limine (Boot{num:04X}) back to the front of BootOrder"),
        Ok(false) => {}
        Err(e) => log!("could not fix BootOrder: {e}"),
    }
}

/// The Limine entry to advertise for this OS, if Limine supports one-shot entries.
fn own_loader_entry() -> Option<String> {
    if !efi::loader_supports_oneshot() {
        return None;
    }
    let e = efi::loader_entry_selected()?;
    // Booting a snapshot is a one-off recovery; don't make it the target.
    if e.to_lowercase().contains("snapshot") {
        return None;
    }
    Some(e)
}

fn session(
    c: &mut Client,
    cfg: &Config,
    t: &Topics,
    known: &mut HashMap<String, String>,
) -> io::Result<Action> {
    let state = serde_json::json!({
        "os": platform::OS_NAME,
        "boot_time": platform::boot_time(),
        "version": env!("CARGO_PKG_VERSION"),
    });
    c.publish(&t.availability, b"online", true)?;
    c.publish(&t.state, state.to_string().as_bytes(), true)?;
    if let Some(e) = own_loader_entry() {
        c.publish(&t.loader_entry, e.as_bytes(), true)?;
        known.insert(platform::OS_NAME.into(), e);
    }
    // loader_entry first: its retained messages then arrive before pending_boot.
    c.subscribe(&[&t.loader_entries, &t.pending, &t.command])?;
    let prefix = t.pending.trim_end_matches("pending_boot");

    while !stopping() {
        let Some(msg) = c.poll()? else { continue };
        if let Some(os) = msg.topic.strip_prefix(prefix).and_then(|r| r.strip_suffix("/loader_entry")) {
            let v = String::from_utf8_lossy(&msg.payload).trim().to_string();
            if v.is_empty() {
                known.remove(os);
            } else {
                known.insert(os.to_string(), v);
            }
        } else if msg.topic == t.pending {
            if msg.payload.is_empty() {
                continue; // flag cleared
            }
            let action = handle_pending(c, cfg, t, known, &msg.payload)?;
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

fn handle_pending(
    c: &mut Client,
    cfg: &Config,
    t: &Topics,
    known: &HashMap<String, String>,
    payload: &[u8],
) -> io::Result<Action> {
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
    if p.target == platform::OS_NAME {
        log!("pending_boot target is the running OS, nothing to do");
        return Ok(Action::None);
    }
    let (uefi_spec, loader_override) = match p.target.as_str() {
        "linux" => (&cfg.linux_entry, &cfg.loader_linux_entry),
        "windows" => (&cfg.windows_entry, &cfg.loader_windows_entry),
        other => {
            log!("ignoring pending_boot with unknown target {other}");
            return Ok(Action::None);
        }
    };
    // Preferred: boot Limine and select the target's menu entry one-shot, so
    // Limine's remember_last_entry also records this boot.
    let loader_entry = loader_override.clone().or_else(|| known.get(&p.target).cloned());
    if dry() {
        match &loader_entry {
            Some(e) => log!("dry-run: would set LoaderEntryOneShot \"{e}\" + BootNext \"{}\"", cfg.linux_entry),
            None => log!("dry-run: would set BootNext to \"{uefi_spec}\" ({})", p.target),
        }
        return Ok(Action::Reboot);
    }
    let result = match &loader_entry {
        Some(e) => efi::set_loader_oneshot(e)
            .and_then(|_| efi::resolve(&cfg.linux_entry))
            .and_then(|n| efi::set_boot_next(n).map(|_| format!("{n:04X} + loader entry \"{e}\"")))
            .or_else(|err| {
                log!("one-shot loader entry failed ({err}), falling back to BootNext only");
                efi::resolve(uefi_spec).and_then(|n| efi::set_boot_next(n).map(|_| format!("{n:04X}")))
            }),
        None => efi::resolve(uefi_spec).and_then(|n| efi::set_boot_next(n).map(|_| format!("{n:04X}"))),
    };
    match result {
        Ok(desc) => log!("BootNext set to {desc} ({}), rebooting", p.target),
        Err(e) => {
            log!("cannot set boot target {}: {e}", p.target);
            return Ok(Action::None);
        }
    }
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
