mod agent;
mod config;
mod efi;
mod log;
mod mqtt;
mod platform;
mod update;

use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "tinyagent - Home Assistant dual-boot agent

Usage: tinyagent <command> [--config PATH]

Commands:
  run [--dry-run]      Run in the foreground (--dry-run: log BootNext and power
                       actions instead of doing them)
  install              Write a config template if missing, install and start the
                       system service (systemd / Windows service). Needs root/admin.
  uninstall            Stop and remove the service
  list-boot            Show UEFI boot entries and which ones the config resolves to
  boot-next <target>   Set UEFI BootNext only (linux, windows or 4 hex digits)
  update [--check]     Install the latest GitHub release and restart the service
                       (--check: only report whether an update exists)
  version              Print version

Default config: /etc/tinyagent.toml or %ProgramData%\\tinyagent\\tinyagent.toml";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_path = config::default_path();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" if i + 1 < args.len() => {
                config_path = PathBuf::from(&args[i + 1]);
                i += 1;
            }
            "-h" | "--help" => positional.insert(0, "help".to_string()),
            "--dry-run" => agent::DRY_RUN.store(true, std::sync::atomic::Ordering::SeqCst),
            a => positional.push(a.to_string()),
        }
        i += 1;
    }
    let cmd = positional.first().map(String::as_str).unwrap_or("help");

    let result: Result<(), String> = match cmd {
        "run" => config::load(&config_path).map(|cfg| {
            platform::install_signal_handlers();
            agent::run(&cfg);
        }),
        #[cfg(windows)]
        "service" => platform::run_service(config_path).map_err(|e| e.to_string()),
        "install" => install(&config_path),
        "uninstall" => platform::uninstall().map_err(|e| e.to_string()).map(|_| println!("removed")),
        "list-boot" => list_boot(&config_path),
        "boot-next" => boot_next(&config_path, positional.get(1).map(String::as_str)),
        "update" => self_update(&config_path, positional.iter().any(|a| a == "--check")),
        "version" | "--version" | "-V" => {
            println!("tinyagent {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "help" => {
            println!("{HELP}");
            Ok(())
        }
        other => Err(format!("unknown command: {other}\n\n{HELP}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn install(path: &PathBuf) -> Result<(), String> {
    if config::write_template(path).map_err(|e| e.to_string())? {
        println!("wrote config template to {} - edit it, then run install again", path.display());
        return Ok(());
    }
    config::load(path)?;
    platform::install(path).map_err(|e| e.to_string())?;
    println!("service installed and started (config: {})", path.display());
    Ok(())
}

fn list_boot(path: &PathBuf) -> Result<(), String> {
    let cfg = config::load(path).unwrap_or_default();
    let entries = efi::entries().map_err(|e| e.to_string())?;
    let current = efi::boot_current();
    let order = efi::boot_order();
    let order_s: Vec<String> = order.iter().map(|n| format!("{n:04X}")).collect();
    println!("BootOrder: {}", order_s.join(","));
    for e in &entries {
        let mark = if Some(e.num) == current { "*" } else { " " };
        let act = if e.active { "" } else { " (inactive)" };
        println!("{mark} Boot{:04X}  {}{act}", e.num, e.desc);
    }
    println!(
        "Boot loader: one-shot entries {}, this OS booted from {}",
        if efi::loader_supports_oneshot() { "supported" } else { "not supported" },
        efi::loader_entry_selected().map(|e| format!("\"{e}\"")).unwrap_or_else(|| "-".into())
    );
    for (os, spec) in [("linux", &cfg.linux_entry), ("windows", &cfg.windows_entry)] {
        match efi::resolve(spec) {
            Ok(n) => println!("{os:8} -> Boot{n:04X}  (\"{spec}\")"),
            Err(e) => println!("{os:8} -> NOT FOUND: {e}"),
        }
    }
    Ok(())
}

fn boot_next(path: &PathBuf, target: Option<&str>) -> Result<(), String> {
    let cfg = config::load(path).unwrap_or_default();
    let spec = match target {
        Some("linux") => cfg.linux_entry.clone(),
        Some("windows") => cfg.windows_entry.clone(),
        Some(s) => s.to_string(),
        None => return Err("usage: tinyagent boot-next <linux|windows|XXXX>".into()),
    };
    let n = efi::resolve(&spec).map_err(|e| e.to_string())?;
    efi::set_boot_next(n).map_err(|e| e.to_string())?;
    println!("BootNext = Boot{n:04X}");
    Ok(())
}

fn self_update(path: &PathBuf, check_only: bool) -> Result<(), String> {
    let cfg = config::load(path).unwrap_or_default();
    let current = env!("CARGO_PKG_VERSION");
    match update::update(&cfg.update_repo, check_only).map_err(|e| e.to_string())? {
        update::Outcome::UpToDate(tag) => println!("up to date (installed {current}, latest {tag})"),
        update::Outcome::Available(tag) => println!("update available: {current} -> {tag}"),
        update::Outcome::Updated(tag) => {
            println!("updated {current} -> {tag}");
            match platform::restart_service() {
                Ok(true) => println!("service restarted"),
                Ok(false) => {}
                Err(e) => return Err(format!("updated, but service restart failed: {e}")),
            }
        }
    }
    Ok(())
}
