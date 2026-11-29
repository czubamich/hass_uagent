use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

pub const OS_NAME: &str = "linux";

const EFIVARS: &str = "/sys/firmware/efi/efivars";
const GLOBAL_GUID: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const ATTRS: u32 = 0x7; // NON_VOLATILE | BOOTSERVICE_ACCESS | RUNTIME_ACCESS

// From <linux/fs.h>; the kernel reads/writes an int for these ioctls.
const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
const FS_IOC_SETFLAGS: libc::c_ulong = 0x4008_6602;
const FS_IMMUTABLE_FL: libc::c_int = 0x10;

pub fn read_var(name: &str) -> io::Result<Vec<u8>> {
    read_var_in(GLOBAL_GUID, name)
}

pub fn write_var(name: &str, data: &[u8]) -> io::Result<()> {
    write_var_in(GLOBAL_GUID, name, data)
}

/// `guid` in lowercase 8-4-4-4-12 form.
pub fn read_var_in(guid: &str, name: &str) -> io::Result<Vec<u8>> {
    let d = fs::read(format!("{EFIVARS}/{name}-{guid}"))?;
    Ok(d.get(4..).unwrap_or_default().to_vec())
}

fn clear_immutable(path: &str) {
    let Ok(f) = File::open(path) else { return };
    let fd = f.as_raw_fd();
    let mut flags: libc::c_int = 0;
    unsafe {
        if libc::ioctl(fd, FS_IOC_GETFLAGS as _, &mut flags) == 0 && flags & FS_IMMUTABLE_FL != 0 {
            flags &= !FS_IMMUTABLE_FL;
            libc::ioctl(fd, FS_IOC_SETFLAGS as _, &flags);
        }
    }
}

pub fn write_var_in(guid: &str, name: &str, data: &[u8]) -> io::Result<()> {
    let path = format!("{EFIVARS}/{name}-{guid}");
    clear_immutable(&path);
    let mut buf = ATTRS.to_le_bytes().to_vec();
    buf.extend_from_slice(data);
    // efivarfs needs attributes + data in a single write().
    // No O_TRUNC: efivarfs replaces the whole variable on write.
    let mut f = OpenOptions::new().write(true).create(true).truncate(false).open(&path)?;
    let n = f.write(&buf)?;
    if n != buf.len() {
        return Err(io::Error::other("short write to efivarfs"));
    }
    Ok(())
}

pub fn extra_boot_numbers() -> Vec<u16> {
    let mut v = Vec::new();
    if let Ok(rd) = fs::read_dir(EFIVARS) {
        for e in rd.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if let Some(rest) = n.strip_prefix("Boot") {
                if rest.len() > 4 && rest.as_bytes()[4] == b'-' && rest.ends_with(GLOBAL_GUID) {
                    if let Ok(num) = u16::from_str_radix(&rest[..4], 16) {
                        v.push(num);
                    }
                }
            }
        }
    }
    v.sort_unstable();
    v
}

/// Unix time of the last boot, from /proc/stat.
pub fn boot_time() -> u64 {
    fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("btime ").and_then(|v| v.trim().parse().ok()))
        })
        .unwrap_or(0)
}

fn systemctl(verb: &str) -> io::Result<()> {
    let st = Command::new("systemctl").arg(verb).status()?;
    if st.success() { Ok(()) } else { Err(io::Error::other(format!("systemctl {verb} failed: {st}"))) }
}

pub fn reboot() -> io::Result<()> {
    systemctl("reboot")
}

pub fn poweroff() -> io::Result<()> {
    systemctl("poweroff")
}

pub static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

pub fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
}

const UNIT_PATH: &str = "/etc/systemd/system/tinyagent.service";

pub fn install(config_path: &std::path::Path) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let unit = format!(
        "[Unit]
Description=TinyAgent - Home Assistant dual-boot agent
# No network-online.target: waiting for it is slow; the agent retries the
# broker every 250 ms instead, so it reacts as soon as the network is up.
After=network.target

[Service]
ExecStart={} run --config {}
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
",
        exe.display(),
        config_path.display()
    );
    fs::write(UNIT_PATH, unit)?;
    Command::new("systemctl").arg("daemon-reload").status()?;
    let st = Command::new("systemctl").args(["enable", "--now", "tinyagent.service"]).status()?;
    if !st.success() {
        return Err(io::Error::other("systemctl enable failed"));
    }
    Ok(())
}

pub fn uninstall() -> io::Result<()> {
    let _ = Command::new("systemctl").args(["disable", "--now", "tinyagent.service"]).status();
    match fs::remove_file(UNIT_PATH) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    Command::new("systemctl").arg("daemon-reload").status()?;
    Ok(())
}

// ---------- self-update ----------

pub const RELEASE_ASSET: &str = "tinyagent-linux-x86_64";

pub fn replace_exe(exe: &std::path::Path, new: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(new, fs::Permissions::from_mode(0o755))?;
    // rename() swaps the file atomically; the running process keeps the old inode.
    fs::rename(new, exe)
}

/// Restarts the systemd service if it is running. Safe to call from inside
/// the service: --no-block returns at once and systemd then stops us.
pub fn restart_service() -> io::Result<bool> {
    let active = Command::new("systemctl")
        .args(["is-active", "--quiet", "tinyagent.service"])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !active {
        return Ok(false);
    }
    let st = Command::new("systemctl").args(["restart", "--no-block", "tinyagent.service"]).status()?;
    if st.success() { Ok(true) } else { Err(io::Error::other("systemctl restart failed")) }
}

pub fn cleanup_after_update() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = fs::remove_file(exe.with_file_name(".tinyagent.download"));
    }
}
