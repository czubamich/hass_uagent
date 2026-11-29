use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::{
    GetFirmwareEnvironmentVariableW, SetFirmwareEnvironmentVariableExW,
};

pub const OS_NAME: &str = "windows";
const SERVICE_NAME: &str = "tinyagent";
const GLOBAL_GUID: &str = "{8BE4DF61-93CA-11D2-AA0D-00E098032B8C}";
const ATTRS: u32 = 0x7; // NON_VOLATILE | BOOTSERVICE_ACCESS | RUNTIME_ACCESS
const ERROR_NOT_ALL_ASSIGNED: u32 = 1300;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Firmware variable access needs SeSystemEnvironmentPrivilege enabled in the
/// process token (LocalSystem and elevated admins hold it, disabled by default).
fn enable_privilege() -> io::Result<()> {
    static RESULT: OnceLock<Option<u32>> = OnceLock::new();
    let r = *RESULT.get_or_init(|| unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return Some(GetLastError());
        }
        let mut luid = LUID { LowPart: 0, HighPart: 0 };
        let name = wide("SeSystemEnvironmentPrivilege");
        if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) == 0 {
            let e = GetLastError();
            CloseHandle(token);
            return Some(e);
        }
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
        };
        let ok = AdjustTokenPrivileges(token, 0, &tp, 0, std::ptr::null_mut(), std::ptr::null_mut());
        let err = GetLastError();
        CloseHandle(token);
        if ok == 0 {
            Some(err)
        } else if err == ERROR_NOT_ALL_ASSIGNED {
            Some(ERROR_NOT_ALL_ASSIGNED)
        } else {
            None
        }
    });
    match r {
        None => Ok(()),
        Some(code) => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

pub fn read_var(name: &str) -> io::Result<Vec<u8>> {
    read_var_in(GLOBAL_GUID, name)
}

pub fn write_var(name: &str, data: &[u8]) -> io::Result<()> {
    write_var_in(GLOBAL_GUID, name, data)
}

fn win_guid(guid: &str) -> String {
    if guid.starts_with('{') { guid.to_string() } else { format!("{{{}}}", guid.to_uppercase()) }
}

/// `guid` in 8-4-4-4-12 form, with or without braces.
pub fn read_var_in(guid: &str, name: &str) -> io::Result<Vec<u8>> {
    enable_privilege()?;
    let n = wide(name);
    let g = wide(&win_guid(guid));
    let mut buf = vec![0u8; 8192];
    let len = unsafe {
        GetFirmwareEnvironmentVariableW(n.as_ptr(), g.as_ptr(), buf.as_mut_ptr().cast(), buf.len() as u32)
    };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(len as usize);
    Ok(buf)
}

pub fn write_var_in(guid: &str, name: &str, data: &[u8]) -> io::Result<()> {
    enable_privilege()?;
    let n = wide(name);
    let g = wide(&win_guid(guid));
    let ok = unsafe {
        SetFirmwareEnvironmentVariableExW(n.as_ptr(), g.as_ptr(), data.as_ptr().cast(), data.len() as u32, ATTRS)
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Windows has no simple way to enumerate firmware variables, so probe the
/// low entry numbers in addition to BootOrder.
pub fn extra_boot_numbers() -> Vec<u16> {
    (0u16..0x20).collect()
}

pub fn boot_time() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    now.saturating_sub(unsafe { GetTickCount64() } / 1000)
}

fn shutdown_exe(args: &[&str]) -> io::Result<()> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let st = Command::new(format!(r"{root}\System32\shutdown.exe")).args(args).status()?;
    if st.success() { Ok(()) } else { Err(io::Error::other(format!("shutdown.exe failed: {st}"))) }
}

pub fn reboot() -> io::Result<()> {
    shutdown_exe(&["/r", "/t", "0", "/f"])
}

pub fn poweroff() -> io::Result<()> {
    shutdown_exe(&["/s", "/t", "0", "/f"])
}

pub static STOP: AtomicBool = AtomicBool::new(false);

pub fn install_signal_handlers() {}

// ---------- Windows service ----------

/// windows-service hides the OS error behind "IO error in winapi call".
fn werr(context: &str) -> impl Fn(windows_service::Error) -> io::Error + '_ {
    move |e| match e {
        windows_service::Error::Winapi(inner) => io::Error::new(inner.kind(), format!("{context}: {inner}")),
        other => io::Error::other(format!("{context}: {other}")),
    }
}

const ERROR_SERVICE_ALREADY_RUNNING: i32 = 1056;

static SERVICE_CONFIG: OnceLock<PathBuf> = OnceLock::new();

define_windows_service!(ffi_service_main, service_main);

pub fn run_service(config_path: PathBuf) -> io::Result<()> {
    let _ = SERVICE_CONFIG.set(config_path);
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .map_err(werr("service dispatcher (this command is for the service manager; use `run` in a terminal)"))
}

fn status(state: ServiceState) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: if state == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::from_secs(3),
        process_id: None,
    }
}

fn service_main(_args: Vec<OsString>) {
    let handler = |ev| match ev {
        ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
            STOP.store(true, Ordering::SeqCst);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(h) = service_control_handler::register(SERVICE_NAME, handler) else { return };
    let _ = h.set_service_status(status(ServiceState::Running));
    let path = SERVICE_CONFIG.get().cloned().unwrap_or_else(crate::config::default_path);
    crate::log::to_file(&path.with_file_name("tinyagent.log"));
    match crate::config::load(&path) {
        Ok(cfg) => crate::agent::run(&cfg),
        Err(e) => crate::log!("{e}"),
    }
    let _ = h.set_service_status(status(ServiceState::Stopped));
}

pub fn install(config_path: &Path) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let mgr = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(werr("open service manager (run as Administrator)"))?;
    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: "TinyAgent".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: vec!["service".into(), "--config".into(), config_path.into()],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let access = ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::QUERY_STATUS;
    // Re-running install updates an existing service instead of failing.
    let svc = match mgr.open_service(SERVICE_NAME, access) {
        Ok(svc) => {
            if svc.query_status().map(|s| s.current_state != ServiceState::Stopped).unwrap_or(false) {
                let _ = svc.stop();
                for _ in 0..50 {
                    std::thread::sleep(Duration::from_millis(100));
                    if svc.query_status().map(|s| s.current_state == ServiceState::Stopped).unwrap_or(true) {
                        break;
                    }
                }
            }
            svc.change_config(&info).map_err(werr("update service"))?;
            svc
        }
        Err(_) => mgr.create_service(&info, access).map_err(werr("create service"))?,
    };
    let _ = svc.set_description("Home Assistant dual-boot agent (reports OS, switches boot target)");
    let _ = svc.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(2) };
            3
        ]),
    });

    // Let Home Assistant ping the PC (Windows blocks ICMP echo by default).
    let rule = "name=TinyAgent ICMPv4 echo";
    let _ = Command::new("netsh").args(["advfirewall", "firewall", "delete", "rule", rule]).output();
    let _ = Command::new("netsh")
        .args(["advfirewall", "firewall", "add", "rule", rule, "protocol=icmpv4:8,any", "dir=in", "action=allow"])
        .output();

    match svc.start::<&str>(&[]) {
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(ERROR_SERVICE_ALREADY_RUNNING) => Ok(()),
        r => r.map_err(werr("start service (see C:\\ProgramData\\tinyagent\\tinyagent.log)")),
    }
}

pub fn uninstall() -> io::Result<()> {
    let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(werr("open service manager (run as Administrator)"))?;
    let svc = mgr
        .open_service(SERVICE_NAME, ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS)
        .map_err(werr("open service"))?;
    let _ = svc.stop();
    svc.delete().map_err(werr("delete service"))?;
    let _ = Command::new("netsh")
        .args(["advfirewall", "firewall", "delete", "rule", "name=TinyAgent ICMPv4 echo"])
        .output();
    Ok(())
}

// ---------- self-update ----------

pub const RELEASE_ASSET: &str = "tinyagent-windows-x86_64.exe";

/// A running .exe cannot be overwritten, but it can be renamed.
pub fn replace_exe(exe: &Path, new: &Path) -> io::Result<()> {
    let old = exe.with_file_name("tinyagent.old.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old)?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e);
    }
    Ok(())
}

/// Restarts the service if it is running, from a detached PowerShell so it
/// also works when called from inside the service itself.
pub fn restart_service() -> io::Result<bool> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    let running = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .and_then(|m| m.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS))
        .and_then(|s| s.query_status())
        .map(|st| st.current_state == ServiceState::Running)
        .unwrap_or(false);
    if !running {
        return Ok(false);
    }
    Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", "Restart-Service -Name tinyagent -Force"])
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()?;
    Ok(true)
}

pub fn cleanup_after_update() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_file_name("tinyagent.old.exe"));
        let _ = std::fs::remove_file(exe.with_file_name(".tinyagent.download"));
    }
}
