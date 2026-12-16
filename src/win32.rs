use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::c_void;
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::{mpsc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use regex::Regex;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, BOOL, ERROR_ALREADY_EXISTS, FILETIME, HANDLE, HWND,
    INVALID_HANDLE_VALUE, LPARAM, RECT, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetProcessTimes, OpenProcess, ProcessPowerThrottling, ReleaseMutex,
    SetPriorityClass, SetProcessInformation, TerminateProcess, WaitForSingleObject,
    BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_SET_QUOTA, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumChildWindows, EnumWindows, GetClassNameW, GetWindowPlacement,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
    IsWindowVisible, MoveWindow, SetForegroundWindow, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, SPI_GETWORKAREA, SW_RESTORE, SW_SHOWNORMAL, WINDOWPLACEMENT,
};

use crate::accounts::AccountWindowRect;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MONITORINFOF_PRIMARY: u32 = 1;

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn attach_parent_console_if_cli() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--check-once" || a == "--help" || a == "-h") {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

pub fn protect_secret(plaintext: &str) -> Result<String, String> {
    let raw = plaintext.as_bytes();
    let desc = to_wide_null("RobloxAutoRejoinCookie");
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &mut in_blob,
            desc.as_ptr(),
            null(),
            null_mut(),
            null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("DPAPI CryptProtectData failed (error {err})"));
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let encoded = format!("dpapi:{}", B64.encode(slice));
    unsafe {
        if !out_blob.pbData.is_null() {
            LocalFree(out_blob.pbData as *mut c_void);
        }
    }
    Ok(encoded)
}

pub fn unprotect_secret(token: &str) -> Result<String, String> {
    let Some(b64_part) = token.strip_prefix("dpapi:") else {
        return Err("Unsupported encrypted secret format (expected 'dpapi:' prefix)".to_string());
    };
    let cipher = B64
        .decode(b64_part.as_bytes())
        .map_err(|e| format!("Invalid base64 DPAPI secret: {e}"))?;
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &mut in_blob,
            null_mut(),
            null(),
            null_mut(),
            null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("DPAPI CryptUnprotectData failed (error {err})"));
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let plain = String::from_utf8(slice.to_vec())
        .map_err(|e| format!("Decrypted secret is not UTF-8: {e}"))?;
    unsafe {
        if !out_blob.pbData.is_null() {
            LocalFree(out_blob.pbData as *mut c_void);
        }
    }
    Ok(plain)
}

pub struct AppSingleInstanceGuard {
    handle: isize,
}

impl AppSingleInstanceGuard {
    pub fn acquire() -> Result<Self, ()> {
        Self::acquire_named("Local\\RainbloxApp_SingleInstance_v1")
    }

    pub fn acquire_named(mutex_name: &str) -> Result<Self, ()> {
        let wname = to_wide_null(mutex_name);
        let h: HANDLE = unsafe { CreateMutexW(null(), 0, wname.as_ptr()) };
        if h.is_null() {
            return Ok(Self { handle: 0 });
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(h);
            }
            return Err(());
        }
        Ok(Self { handle: h as isize })
    }
}

impl Drop for AppSingleInstanceGuard {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                let _ = CloseHandle(self.handle as HANDLE);
            }
            self.handle = 0;
        }
    }
}

unsafe extern "system" fn enum_rainblox_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    let mut title_buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
    if len <= 0 {
        return 1;
    }
    let title = String::from_utf16_lossy(&title_buf[..len as usize]);
    if !title.to_ascii_lowercase().starts_with("rainblox") {
        return 1;
    }
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if GetWindowRect(hwnd, &mut rect) != 0 {
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w >= 200 && h >= 200 {
            let out = &mut *(lparam as *mut isize);
            *out = hwnd as isize;
            return 0;
        }
    }
    1
}

pub fn bring_existing_rainblox_to_front() -> bool {
    let mut found: isize = 0;
    let ptr = &mut found as *mut isize as LPARAM;
    unsafe {
        let _ = EnumWindows(Some(enum_rainblox_window_cb), ptr);
    }
    if found == 0 {
        return false;
    }
    let hwnd = found as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

struct GuardState {
    release_tx: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    status: String,
    detail: String,
}

pub struct MultiInstanceGuard {
    mutex_names: Vec<String>,
    inner: Mutex<GuardState>,
}

impl MultiInstanceGuard {
    pub fn new(mutex_names: Option<Vec<String>>) -> Self {
        let names = mutex_names.unwrap_or_else(|| {
            vec![
                "ROBLOX_singletonEvent".to_string(),
                "ROBLOX_singletonMutex".to_string(),
            ]
        });
        Self {
            mutex_names: names,
            inner: Mutex::new(GuardState {
                release_tx: None,
                thread: None,
                status: "DISABLED".to_string(),
                detail: "Multi-instance lock disabled".to_string(),
            }),
        }
    }

    pub fn status(&self) -> (String, String) {
        let g = self.inner.lock().expect("guard mutex");
        (g.status.clone(), g.detail.clone())
    }

    pub fn acquire(&self) -> (String, String) {
        let mut g = self.inner.lock().expect("guard mutex");
        if g.thread.is_some() {
            return (g.status.clone(), g.detail.clone());
        }

        let names = self.mutex_names.clone();
        let (ready_tx, ready_rx) = mpsc::channel::<(String, String, bool)>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let handle = thread::Builder::new()
            .name("RobloxMultiInstanceMutex".to_string())
            .spawn(move || {
                let mut acquired: Vec<(isize, bool)> = Vec::new();
                let mut all_owned = true;
                let mut any_opened = false;

                for name in &names {
                    let wname = to_wide_null(name);
                    let h: HANDLE = unsafe { CreateMutexW(null(), 1, wname.as_ptr()) };
                    let err = unsafe { GetLastError() };
                    if h.is_null() {
                        all_owned = false;
                        continue;
                    }
                    any_opened = true;
                    let owned = if err == 0 {
                        true
                    } else if err == ERROR_ALREADY_EXISTS {
                        let wr = unsafe { WaitForSingleObject(h, 0) };
                        wr == WAIT_OBJECT_0 || wr == WAIT_ABANDONED
                    } else {
                        false
                    };
                    if !owned {
                        all_owned = false;
                    }
                    acquired.push((h as isize, owned));
                }

                if !any_opened {
                    let _ = ready_tx.send((
                        "BLOCKED".to_string(),
                        "Roblox already holds singletonEvent — close Roblox once to unlock".to_string(),
                        false,
                    ));
                    return;
                }

                let (status, detail) = if all_owned {
                    (
                        "ACTIVE".to_string(),
                        "Multi-instance lock active (owned by Rainblox)".to_string(),
                    )
                } else {
                    (
                        "SHARED".to_string(),
                        "Multi-instance mutex already held externally".to_string(),
                    )
                };
                let _ = ready_tx.send((status, detail, true));

                let _ = release_rx.recv();

                for (h_raw, owned) in acquired {
                    let h = h_raw as HANDLE;
                    unsafe {
                        if owned {
                            let _ = ReleaseMutex(h);
                        }
                        let _ = CloseHandle(h);
                    }
                }
            })
            .expect("spawn mutex owner thread");

        let (status, detail, kept) = ready_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|_| {
                (
                    "BLOCKED".to_string(),
                    "Timed out acquiring multi-instance mutex".to_string(),
                    false,
                )
            });

        g.status = status.clone();
        g.detail = detail.clone();
        if kept {
            g.release_tx = Some(release_tx);
            g.thread = Some(handle);
        } else {
            drop(release_tx);
            let _ = handle.join();
            g.release_tx = None;
            g.thread = None;
        }
        (status, detail)
    }

    pub fn release(&self) {
        let mut g = self.inner.lock().expect("guard mutex");
        if let Some(tx) = g.release_tx.take() {
            let _ = tx.send(());
        }
        if let Some(th) = g.thread.take() {
            let _ = th.join();
        }
        g.status = "DISABLED".to_string();
        g.detail = "Multi-instance lock disabled".to_string();
    }
}

impl Drop for MultiInstanceGuard {
    fn drop(&mut self) {
        self.release();
    }
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn relaunch_as_admin() -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let exe_str = exe.to_string_lossy().to_string();
    let verb = to_wide_null("runas");
    let file = to_wide_null(&exe_str);
    let params = to_wide_null("--autostart");
    let cwd = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let cwd_w = to_wide_null(&cwd);
    let res = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            if cwd.is_empty() { null() } else { cwd_w.as_ptr() },
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) <= 32 {
        return Err(format!("UAC elevation cancelled or failed (code {})", res as isize));
    }
    Ok(())
}

pub fn default_log_dir() -> PathBuf {
    let local = env::var("LOCALAPPDATA").unwrap_or_else(|_| {
        env::var("USERPROFILE")
            .map(|u| format!("{u}\\AppData\\Local"))
            .unwrap_or_else(|_| ".".to_string())
    });
    PathBuf::from(local).join("Roblox").join("logs")
}

pub fn clear_roblox_shared_cookies(local_app_data: Option<&Path>) -> bool {
    let base = match local_app_data {
        Some(p) => p.to_path_buf(),
        None => {
            let local = env::var("LOCALAPPDATA").unwrap_or_else(|_| {
                env::var("USERPROFILE")
                    .map(|u| format!("{u}\\AppData\\Local"))
                    .unwrap_or_else(|_| ".".to_string())
            });
            PathBuf::from(local)
        }
    };
    let storage_dir = base.join("Roblox").join("LocalStorage");
    let targets = [
        storage_dir.join("RobloxCookies.dat"),
        storage_dir.join("RobloxCookies.dat-journal"),
        storage_dir.join("RobloxCookies.dat.tmp"),
    ];
    let mut removed_primary = false;
    for (idx, path) in targets.iter().enumerate() {
        if !path.is_file() {
            continue;
        }
        for attempt in 0..4 {
            if fs::remove_file(path).is_ok() {
                if idx == 0 {
                    removed_primary = true;
                }
                break;
            }
            if attempt < 3 {
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    removed_primary
}

pub fn get_roblox_pids() -> Vec<u32> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return Vec::new();
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut pids = Vec::new();
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        if name.eq_ignore_ascii_case("RobloxPlayerBeta.exe") && entry.th32ProcessID > 0 {
            pids.push(entry.th32ProcessID);
        }
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    pids.sort_unstable();
    pids
}

pub fn get_crash_handler_pids() -> Vec<u32> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return Vec::new();
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut pids = Vec::new();
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        if name.eq_ignore_ascii_case("RobloxCrashHandler.exe") && entry.th32ProcessID > 0 {
            pids.push(entry.th32ProcessID);
        }
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    pids
}

pub fn get_process_creation_time(pid: u32) -> Option<f64> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit_t = creation;
    let mut kernel_t = creation;
    let mut user_t = creation;
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit_t, &mut kernel_t, &mut user_t) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok == 0 {
        return None;
    }
    let ticks = ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
    Some((ticks as f64 / 10_000_000.0) - 11_644_473_600.0)
}

pub fn kill_roblox_pid(pid: u32) -> Result<(), String> {
    if pid == 0 {
        return Ok(());
    }
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if handle.is_null() {
        let err = unsafe { GetLastError() };
        if err == 5 {
            return Err(format!("Access denied closing PID {pid} (run as Admin)"));
        }
        // Error 87 = invalid parameter / process already exited
        if err == 87 {
            return Ok(());
        }
        return Err(format!("Cannot open PID {pid} (error {err})"));
    }
    let ok = unsafe { TerminateProcess(handle, 1) };
    let err = unsafe { GetLastError() };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok == 0 && err == 5 {
        return Err(format!("Access denied closing PID {pid} (run as Admin)"));
    }
    Ok(())
}

pub fn kill_all_roblox_processes() -> Result<(), String> {
    let mut all = get_roblox_pids();
    all.extend(get_crash_handler_pids());
    for pid in all {
        kill_roblox_pid(pid)?;
    }
    Ok(())
}

fn can_tcp_connect(host_port: &str, timeout: Duration) -> bool {
    let Ok(addrs) = host_port.to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, timeout).is_ok() {
            return true;
        }
    }
    false
}

pub fn check_internet() -> bool {
    let timeout = Duration::from_secs(3);
    can_tcp_connect("www.roblox.com:443", timeout)
        && can_tcp_connect("clientsettingscdn.roblox.com:443", timeout)
}

pub fn check_tcp_endpoint_ms(host_port: &str, timeout: Duration) -> Result<u64, String> {
    let start = Instant::now();
    let addrs = host_port
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {host_port}: {e}"))?;
    let mut last_err = String::from("No resolved addresses");
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(_) => return Ok(start.elapsed().as_millis() as u64),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("TCP connect failed for {host_port}: {last_err}"))
}

pub fn find_roblox_player_exe() -> Option<PathBuf> {
    let local = env::var("LOCALAPPDATA").unwrap_or_else(|_| {
        env::var("USERPROFILE")
            .map(|u| format!("{u}\\AppData\\Local"))
            .unwrap_or_default()
    });
    let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    let roots = [
        PathBuf::from(local).join("Roblox").join("Versions"),
        PathBuf::from(r"C:\Program Files (x86)\Roblox\Versions"),
    ];
    for root in &roots {
        let Ok(rd) = fs::read_dir(root) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if name.starts_with("version-") {
                let exe = p.join("RobloxPlayerBeta.exe");
                if let Ok(meta) = fs::metadata(&exe) {
                    if meta.is_file() {
                        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                        candidates.push((mtime, exe));
                    }
                }
            }
        }
    }
    if candidates.is_empty() {
        let re = Regex::new(r#"([A-Za-z]:\\[^\r\n"]+RobloxPlayerBeta\.exe)"#).ok()?;
        let _ = re;
        return None;
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.into_iter().next().map(|(_, p)| p)
}

pub fn launch_roblox_protocol(uri: &str, clear_shared_cookies: bool) -> Result<Option<u32>, String> {
    if !uri.starts_with("roblox://") && !uri.starts_with("roblox-player:") {
        return Err(format!("Refusing invalid Roblox URI: {uri}"));
    }
    if uri.starts_with("roblox-player:") && clear_shared_cookies {
        let _ = clear_roblox_shared_cookies(None);
    }
    if let Some(exe) = find_roblox_player_exe() {
        let mut cmd = Command::new(&exe);
        cmd.arg(uri);
        if let Some(parent) = exe.parent() {
            cmd.current_dir(parent);
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let child = cmd.spawn().map_err(|e| format!("Failed to spawn Roblox: {e}"))?;
        let pid = child.id();
        return Ok(if pid > 0 { Some(pid) } else { None });
    }
    let w_uri = to_wide_null(uri);
    let open_verb = to_wide_null("open");
    let res = unsafe {
        ShellExecuteW(
            null_mut(),
            open_verb.as_ptr(),
            w_uri.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) <= 32 {
        return Err("No Roblox executable installed or ShellExecute failed".to_string());
    }
    Ok(None)
}

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub index: usize,
    pub primary: bool,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub label: String,
}

unsafe extern "system" fn enum_monitor_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = &mut *(lparam as *mut Vec<MonitorInfo>);
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut mi) != 0 {
        let w = (mi.rcWork.right - mi.rcWork.left).max(320);
        let h = (mi.rcWork.bottom - mi.rcWork.top).max(240);
        list.push(MonitorInfo {
            index: list.len(),
            primary: (mi.dwFlags & MONITORINFOF_PRIMARY) != 0,
            left: mi.rcWork.left,
            top: mi.rcWork.top,
            width: w,
            height: h,
            label: String::new(),
        });
    }
    1
}

pub fn list_monitors() -> Vec<MonitorInfo> {
    let mut list: Vec<MonitorInfo> = Vec::new();
    let ptr = &mut list as *mut Vec<MonitorInfo> as LPARAM;
    let _ = unsafe { EnumDisplayMonitors(null_mut(), null(), Some(enum_monitor_cb), ptr) };

    if list.is_empty() {
        let mut work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        unsafe {
            let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut c_void, 0);
        }
        let w = (work.right - work.left).max(320);
        let h = (work.bottom - work.top).max(240);
        return vec![MonitorInfo {
            index: 0,
            primary: true,
            left: work.left,
            top: work.top,
            width: w,
            height: h,
            label: format!("Primary ({w}x{h})"),
        }];
    }

    list.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then_with(|| a.left.cmp(&b.left))
            .then_with(|| a.top.cmp(&b.top))
    });
    for (idx, m) in list.iter_mut().enumerate() {
        m.index = idx;
        let tag = if m.primary {
            "Primary".to_string()
        } else {
            format!("Monitor {}", idx + 1)
        };
        m.label = format!("{tag} ({}x{})", m.width, m.height);
    }
    list
}

struct EnumVisibleCtx {
    target: HashSet<u32>,
    visible: HashSet<u32>,
    best_by_pid: HashMap<u32, (i64, isize)>,
}

unsafe fn get_window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

unsafe fn get_window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    let ctx = &mut *(lparam as *mut EnumVisibleCtx);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if !ctx.target.contains(&pid) {
        return 1;
    }
    if get_window_class_name(hwnd) == "#32770" {
        return 1;
    }
    if IsIconic(hwnd) != 0 {
        let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if unsafe { GetWindowPlacement(hwnd, &mut wp) } != 0 {
            let nw = (wp.rcNormalPosition.right - wp.rcNormalPosition.left) as i64;
            let nh = (wp.rcNormalPosition.bottom - wp.rcNormalPosition.top) as i64;
            if nw >= 100 && nh >= 100 {
                ctx.visible.insert(pid);
                let area = nw * nh;
                let replace = match ctx.best_by_pid.get(&pid) {
                    None => true,
                    Some((prev_area, _)) => area > *prev_area,
                };
                if replace {
                    ctx.best_by_pid.insert(pid, (area, hwnd as isize));
                }
            }
        }
        return 1;
    }
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if GetWindowRect(hwnd, &mut rect) != 0 {
        let w = (rect.right - rect.left) as i64;
        let h = (rect.bottom - rect.top) as i64;
        if w >= 100 && h >= 100 {
            ctx.visible.insert(pid);
            let area = w * h;
            let replace = match ctx.best_by_pid.get(&pid) {
                None => true,
                Some((prev_area, _)) => area > *prev_area,
            };
            if replace {
                ctx.best_by_pid.insert(pid, (area, hwnd as isize));
            }
        }
    }
    1
}

pub fn get_visible_roblox_window_pids(candidate_pids: &[u32]) -> Vec<u32> {
    if candidate_pids.is_empty() {
        return Vec::new();
    }
    let mut ctx = EnumVisibleCtx {
        target: candidate_pids.iter().copied().collect(),
        visible: HashSet::new(),
        best_by_pid: HashMap::new(),
    };
    let ptr = &mut ctx as *mut EnumVisibleCtx as LPARAM;
    unsafe {
        let _ = EnumWindows(Some(enum_window_cb), ptr);
    }
    let mut out: Vec<u32> = ctx.visible.into_iter().collect();
    out.sort_unstable();
    out
}

unsafe extern "system" fn enum_dialog_children_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let parts = &mut *(lparam as *mut Vec<String>);
    if get_window_class_name(hwnd).eq_ignore_ascii_case("static") {
        let txt = get_window_text(hwnd);
        let trimmed = txt.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }
    1
}

struct EnumErrorDialogCtx {
    target: HashSet<u32>,
    dialogs: HashMap<u32, String>,
}

unsafe extern "system" fn enum_error_dialog_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    let ctx = &mut *(lparam as *mut EnumErrorDialogCtx);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if !ctx.target.contains(&pid) {
        return 1;
    }
    if get_window_class_name(hwnd) != "#32770" {
        return 1;
    }

    let mut parts: Vec<String> = Vec::new();
    let parts_ptr = &mut parts as *mut Vec<String> as LPARAM;
    let _ = EnumChildWindows(hwnd, Some(enum_dialog_children_cb), parts_ptr);

    let joined = parts
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let message = if !joined.is_empty() {
        joined
    } else {
        let title = get_window_text(hwnd)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !title.is_empty() {
            title
        } else {
            "Roblox error dialog".to_string()
        }
    };
    ctx.dialogs.entry(pid).or_insert(message);
    1
}

pub fn get_roblox_error_dialogs(candidate_pids: &[u32]) -> HashMap<u32, String> {
    if candidate_pids.is_empty() {
        return HashMap::new();
    }
    let mut ctx = EnumErrorDialogCtx {
        target: candidate_pids.iter().copied().collect(),
        dialogs: HashMap::new(),
    };
    let ptr = &mut ctx as *mut EnumErrorDialogCtx as LPARAM;
    unsafe {
        let _ = EnumWindows(Some(enum_error_dialog_cb), ptr);
    }
    ctx.dialogs
}

pub fn dismiss_crash_handler_error_dialogs() -> Vec<(u32, String)> {
    let crash_pids = get_crash_handler_pids();
    if crash_pids.is_empty() {
        return Vec::new();
    }
    let dialogs = get_roblox_error_dialogs(&crash_pids);
    let mut dismissed = Vec::new();
    for (pid, msg) in dialogs {
        if kill_roblox_pid(pid).is_ok() {
            dismissed.push((pid, msg));
        }
    }
    dismissed.sort_by_key(|(pid, _)| *pid);
    dismissed
}

pub fn is_roblox_pid_hung(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let mut ctx = EnumVisibleCtx {
        target: [pid].into_iter().collect(),
        visible: HashSet::new(),
        best_by_pid: HashMap::new(),
    };
    let ptr = &mut ctx as *mut EnumVisibleCtx as LPARAM;
    unsafe {
        let _ = EnumWindows(Some(enum_window_cb), ptr);
    }
    if let Some((_, hwnd_raw)) = ctx.best_by_pid.get(&pid) {
        return unsafe { IsHungAppWindow(*hwnd_raw as HWND) != 0 };
    }
    false
}

pub fn focus_roblox_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let mut ctx = EnumVisibleCtx {
        target: [pid].into_iter().collect(),
        visible: HashSet::new(),
        best_by_pid: HashMap::new(),
    };
    let ptr = &mut ctx as *mut EnumVisibleCtx as LPARAM;
    unsafe {
        let _ = EnumWindows(Some(enum_window_cb), ptr);
    }
    let Some((_, hwnd_raw)) = ctx.best_by_pid.get(&pid) else {
        return false;
    };
    let hwnd = *hwnd_raw as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

const LOW_GRAPHICS_BOOL_FLAGS: &[(&str, bool)] = &[
    ("DFFlagTextureQualityOverrideEnabled", true),
    ("FFlagGlobalIlluminationV2", false),
    ("FFlagDisablePostFx", true),
    ("DFFlagDebugRenderForceTechnologyVoxel", true),
    ("FFlagDebugSkyGray", true),
];

const LOW_GRAPHICS_INT_FLAGS: &[(&str, i64)] = &[
    ("DFIntTextureQualityOverride", 0),
    ("FIntRenderShadowIntensity", 0),
    ("DFIntDebugFRMQualityLevelOverride", 1),
    ("FIntFRMMinGrassDistance", 0),
    ("FIntFRMMaxGrassDistance", 0),
    ("FIntRenderGrassDetailStrands", 0),
    ("DFIntCSGLevelOfDetailSwitchingDistance", 0),
    ("DFIntCSGLevelOfDetailSwitchingDistanceL12", 0),
    ("DFIntCSGLevelOfDetailSwitchingDistanceL23", 0),
    ("DFIntCSGLevelOfDetailSwitchingDistanceL34", 0),
];

pub fn apply_roblox_client_settings(
    fps_cap: u32,
    low_graphics: bool,
    player_exe_override: Option<&Path>,
) -> Result<PathBuf, String> {
    let exe = player_exe_override
        .map(PathBuf::from)
        .or_else(find_roblox_player_exe)
        .ok_or_else(|| "RobloxPlayerBeta.exe version directory not found".to_string())?;
    let version_dir = exe
        .parent()
        .ok_or_else(|| format!("Invalid Roblox exe path: {}", exe.display()))?;
    let settings_dir = version_dir.join("ClientSettings");
    fs::create_dir_all(&settings_dir)
        .map_err(|e| format!("Failed creating ClientSettings dir: {e}"))?;
    let settings_path = settings_dir.join("ClientAppSettings.json");

    let mut map: serde_json::Map<String, serde_json::Value> = if settings_path.is_file() {
        match fs::read_to_string(&settings_path) {
            Ok(raw) => serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&raw)
                .unwrap_or_default(),
            Err(_) => serde_json::Map::new(),
        }
    } else {
        serde_json::Map::new()
    };

    if fps_cap > 0 {
        map.insert(
            "DFIntTaskSchedulerTargetFps".to_string(),
            serde_json::Value::Number(serde_json::Number::from(fps_cap.clamp(10, 240))),
        );
    } else {
        map.remove("DFIntTaskSchedulerTargetFps");
    }

    if low_graphics {
        for &(key, val) in LOW_GRAPHICS_BOOL_FLAGS {
            map.insert(key.to_string(), serde_json::Value::Bool(val));
        }
        for &(key, val) in LOW_GRAPHICS_INT_FLAGS {
            map.insert(
                key.to_string(),
                serde_json::Value::Number(serde_json::Number::from(val)),
            );
        }
    } else {
        for &(key, _) in LOW_GRAPHICS_BOOL_FLAGS {
            map.remove(key);
        }
        for &(key, _) in LOW_GRAPHICS_INT_FLAGS {
            map.remove(key);
        }
    }

    let payload = serde_json::to_string_pretty(&serde_json::Value::Object(map))
        .map_err(|e| format!("Failed serializing ClientAppSettings.json: {e}"))?;
    fs::write(&settings_path, format!("{payload}\n"))
        .map_err(|e| format!("Failed writing {}: {e}", settings_path.display()))?;
    Ok(settings_path)
}

pub fn default_global_basic_settings_path() -> PathBuf {
    let local = env::var("LOCALAPPDATA").unwrap_or_else(|_| {
        env::var("USERPROFILE")
            .map(|u| format!("{u}\\AppData\\Local"))
            .unwrap_or_else(|_| ".".to_string())
    });
    PathBuf::from(local)
        .join("Roblox")
        .join("GlobalBasicSettings_13.xml")
}

fn replace_xml_setting(xml: &str, tag: &str, name: &str, new_val: &str) -> String {
    let pattern = format!(
        r#"(?s)(<{}\s+name="{}">)[^<]*(</{}>)"#,
        regex::escape(tag),
        regex::escape(name),
        regex::escape(tag)
    );
    let Ok(re) = Regex::new(&pattern) else {
        return xml.to_string();
    };
    re.replace(xml, |caps: &regex::Captures| {
        format!("{}{new_val}{}", &caps[1], &caps[2])
    })
    .into_owned()
}

pub fn apply_roblox_global_basic_settings(
    potato_graphics: bool,
    mute_audio: bool,
    xml_path_override: Option<&Path>,
) -> Result<PathBuf, String> {
    let path = xml_path_override
        .map(PathBuf::from)
        .unwrap_or_else(default_global_basic_settings_path);
    let mut xml = fs::read_to_string(&path)
        .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
    if potato_graphics {
        xml = replace_xml_setting(&xml, "int", "GraphicsQualityLevel", "1");
        xml = replace_xml_setting(&xml, "token", "SavedQualityLevel", "1");
        xml = replace_xml_setting(&xml, "bool", "Fullscreen", "false");
    }
    if mute_audio {
        xml = replace_xml_setting(&xml, "float", "MasterVolume", "0");
    }
    fs::write(&path, xml).map_err(|e| format!("Failed writing {}: {e}", path.display()))?;
    Ok(path)
}

pub fn restore_roblox_global_basic_settings(
    xml_path_override: Option<&Path>,
) -> Result<PathBuf, String> {
    let path = xml_path_override
        .map(PathBuf::from)
        .unwrap_or_else(default_global_basic_settings_path);
    let mut xml = fs::read_to_string(&path)
        .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
    xml = replace_xml_setting(&xml, "token", "SavedQualityLevel", "0");
    xml = replace_xml_setting(&xml, "int", "GraphicsQualityLevel", "3");
    xml = replace_xml_setting(&xml, "float", "MasterVolume", "0.5");
    fs::write(&path, xml).map_err(|e| format!("Failed writing {}: {e}", path.display()))?;
    Ok(path)
}

#[derive(Debug, Clone, Default)]
pub struct PotatoTextureReport {
    pub version_dir: PathBuf,
    pub moved_entries: usize,
    pub skipped_locked: usize,
}

fn resolve_textures_paths(player_exe_override: Option<&Path>) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let exe = player_exe_override
        .map(PathBuf::from)
        .or_else(find_roblox_player_exe)
        .ok_or_else(|| "RobloxPlayerBeta.exe version directory not found".to_string())?;
    let version_dir = exe
        .parent()
        .map(PathBuf::from)
        .ok_or_else(|| format!("Invalid Roblox exe path: {}", exe.display()))?;
    let pc_dir = version_dir.join("PlatformContent").join("pc");
    let tex_dir = pc_dir.join("textures");
    let backup_dir = pc_dir.join("textures_rainblox_backup");
    Ok((version_dir, tex_dir, backup_dir))
}

pub fn is_potato_textures_active(player_exe_override: Option<&Path>) -> bool {
    let Ok((_, _, backup_dir)) = resolve_textures_paths(player_exe_override) else {
        return false;
    };
    if !backup_dir.is_dir() {
        return false;
    }
    fs::read_dir(backup_dir)
        .ok()
        .and_then(|mut rd| rd.next())
        .is_some()
}

pub fn apply_potato_textures(
    player_exe_override: Option<&Path>,
) -> Result<PotatoTextureReport, String> {
    let (version_dir, tex_dir, backup_dir) = resolve_textures_paths(player_exe_override)?;
    if !tex_dir.is_dir() {
        return Err(format!("Textures directory not found: {}", tex_dir.display()));
    }
    fs::create_dir_all(&backup_dir)
        .map_err(|e| format!("Failed creating texture backup dir: {e}"))?;

    let mut moved_entries = 0usize;
    let mut skipped_locked = 0usize;
    let rd = fs::read_dir(&tex_dir)
        .map_err(|e| format!("Failed reading {}: {e}", tex_dir.display()))?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.eq_ignore_ascii_case("ui") {
            continue;
        }
        let src = entry.path();
        let dst = backup_dir.join(&name);
        if dst.exists() {
            continue;
        }
        match fs::rename(&src, &dst) {
            Ok(()) => moved_entries += 1,
            Err(_) => skipped_locked += 1,
        }
    }
    Ok(PotatoTextureReport {
        version_dir,
        moved_entries,
        skipped_locked,
    })
}

pub fn restore_potato_textures(player_exe_override: Option<&Path>) -> Result<usize, String> {
    let (_, tex_dir, backup_dir) = resolve_textures_paths(player_exe_override)?;
    if !backup_dir.is_dir() {
        return Ok(0);
    }
    fs::create_dir_all(&tex_dir)
        .map_err(|e| format!("Failed creating textures dir: {e}"))?;
    let mut restored = 0usize;
    let rd = fs::read_dir(&backup_dir)
        .map_err(|e| format!("Failed reading backup dir: {e}"))?;
    for entry in rd.flatten() {
        let src = entry.path();
        let dst = tex_dir.join(entry.file_name());
        if dst.exists() {
            continue;
        }
        if fs::rename(&src, &dst).is_ok() {
            restored += 1;
        }
    }
    let is_empty = fs::read_dir(&backup_dir)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false);
    if is_empty {
        let _ = fs::remove_dir(&backup_dir);
    }
    Ok(restored)
}

pub fn apply_eco_cpu_to_pids(pids: &[u32], mode: &str) -> usize {
    let (priority_class, enable_throttle) = match mode {
        "eco" => (IDLE_PRIORITY_CLASS, true),
        "below_normal" => (BELOW_NORMAL_PRIORITY_CLASS, false),
        _ => (NORMAL_PRIORITY_CLASS, false),
    };

    let mut updated = 0usize;
    for &pid in pids {
        if pid == 0 {
            continue;
        }
        let h = unsafe {
            OpenProcess(
                PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if h.is_null() {
            continue;
        }
        let prio_ok = unsafe { SetPriorityClass(h, priority_class) != 0 };
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: if enable_throttle {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
        };
        let _ = unsafe {
            SetProcessInformation(
                h,
                ProcessPowerThrottling,
                &state as *const PROCESS_POWER_THROTTLING_STATE as *const c_void,
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        };
        unsafe {
            let _ = CloseHandle(h);
        }
        if prio_ok {
            updated += 1;
        }
    }
    updated
}

#[derive(Debug, Clone, Default)]
pub struct RamTrimReport {
    pub trimmed_count: usize,
    pub before_mb: u64,
    pub after_mb: u64,
    pub freed_mb: u64,
}

fn query_working_set_bytes(h: HANDLE) -> u64 {
    let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) };
    if ok != 0 {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

pub fn trim_roblox_memory(pids: &[u32]) -> RamTrimReport {
    let mut trimmed_count = 0usize;
    let mut before_bytes = 0u64;
    let mut after_bytes = 0u64;

    for &pid in pids {
        if pid == 0 {
            continue;
        }
        let h = unsafe {
            OpenProcess(
                PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if h.is_null() {
            continue;
        }
        let b = query_working_set_bytes(h);
        let ok = unsafe { K32EmptyWorkingSet(h) != 0 };
        let a = if ok { query_working_set_bytes(h) } else { b };
        unsafe {
            let _ = CloseHandle(h);
        }
        before_bytes += b;
        after_bytes += a;
        if ok {
            trimmed_count += 1;
        }
    }

    let before_mb = before_bytes / (1024 * 1024);
    let after_mb = after_bytes / (1024 * 1024);
    RamTrimReport {
        trimmed_count,
        before_mb,
        after_mb,
        freed_mb: before_mb.saturating_sub(after_mb),
    }
}

pub fn get_roblox_ram_usage_mb(pids: &[u32]) -> u64 {
    let mut total_bytes = 0u64;
    for &pid in pids {
        if pid == 0 {
            continue;
        }
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            continue;
        }
        total_bytes += query_working_set_bytes(h);
        unsafe {
            let _ = CloseHandle(h);
        }
    }
    total_bytes / (1024 * 1024)
}

pub fn get_roblox_ram_usage_by_pid(pids: &[u32]) -> HashMap<u32, u64> {
    let mut map = HashMap::new();
    for &pid in pids {
        if pid == 0 {
            continue;
        }
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            continue;
        }
        let bytes = query_working_set_bytes(h);
        unsafe {
            let _ = CloseHandle(h);
        }
        map.insert(pid, bytes / (1024 * 1024));
    }
    map
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemResourceInfo {
    pub total_ram_mb: u64,
    pub avail_ram_mb: u64,
    pub ram_used_pct: u8,
    pub cpu_cores: usize,
}

impl Default for SystemResourceInfo {
    fn default() -> Self {
        Self {
            total_ram_mb: 16384,
            avail_ram_mb: 8192,
            ram_used_pct: 50,
            cpu_cores: 4,
        }
    }
}

pub fn get_system_resources() -> SystemResourceInfo {
    let cpu_cores = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let mut ms: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut ms) };
    if ok != 0 && ms.ullTotalPhys > 0 {
        let total_ram_mb = (ms.ullTotalPhys / (1024 * 1024)).max(1);
        let avail_ram_mb = ms.ullAvailPhys / (1024 * 1024);
        let ram_used_pct = ms.dwMemoryLoad.min(100) as u8;
        SystemResourceInfo {
            total_ram_mb,
            avail_ram_mb,
            ram_used_pct,
            cpu_cores,
        }
    } else {
        SystemResourceInfo {
            cpu_cores,
            ..Default::default()
        }
    }
}

pub fn capture_roblox_window_rect(pid: u32) -> Option<AccountWindowRect> {
    if pid == 0 {
        return None;
    }
    let mut ctx = EnumVisibleCtx {
        target: [pid].into_iter().collect(),
        visible: HashSet::new(),
        best_by_pid: HashMap::new(),
    };
    let ptr = &mut ctx as *mut EnumVisibleCtx as LPARAM;
    unsafe {
        let _ = EnumWindows(Some(enum_window_cb), ptr);
    }
    let (_, hwnd_raw) = ctx.best_by_pid.get(&pid)?;
    let hwnd = *hwnd_raw as HWND;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let ok = unsafe { GetWindowRect(hwnd, &mut rect) };
    if ok == 0 {
        return None;
    }
    let width = (rect.right - rect.left).max(320);
    let height = (rect.bottom - rect.top).max(240);
    let cx = rect.left + width / 2;
    let cy = rect.top + height / 2;
    let mons = list_monitors();
    let mon = mons
        .iter()
        .find(|m| cx >= m.left && cx < m.left + m.width && cy >= m.top && cy < m.top + m.height)
        .or_else(|| mons.first())?;
    let mut out = AccountWindowRect {
        monitor: mon.index,
        x: rect.left - mon.left,
        y: rect.top - mon.top,
        width,
        height,
    };
    out.normalize();
    Some(out)
}

pub fn open_nvidia_control_panel() -> Result<(), String> {
    if Command::new("nvcplui.exe").spawn().is_ok() {
        return Ok(());
    }
    if Command::new("explorer.exe")
        .arg(r"shell:AppsFolder\NVIDIACorp.NVIDIAControlPanel_56jybvy8sckqj!NVIDIACorp.NVIDIAControlPanel")
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    Err("NVIDIA Control Panel not found on this system".to_string())
}

pub fn snap_zone_normalized_rects(mode: &str, count: usize) -> Vec<(f32, f32, f32, f32)> {
    match mode {
        "split_50_50" => vec![(0.0, 0.0, 0.5, 1.0), (0.5, 0.0, 0.5, 1.0)],
        "split_65_35" => vec![(0.0, 0.0, 0.65, 1.0), (0.65, 0.0, 0.35, 1.0)],
        "left_main_2_right" => vec![
            (0.0, 0.0, 0.5, 1.0),
            (0.5, 0.0, 0.5, 0.5),
            (0.5, 0.5, 0.5, 0.5),
        ],
        "grid_2x2" => vec![
            (0.0, 0.0, 0.5, 0.5),
            (0.5, 0.0, 0.5, 0.5),
            (0.0, 0.5, 0.5, 0.5),
            (0.5, 0.5, 0.5, 0.5),
        ],
        "cols_3" => vec![
            (0.0, 0.0, 1.0 / 3.0, 1.0),
            (1.0 / 3.0, 0.0, 1.0 / 3.0, 1.0),
            (2.0 / 3.0, 0.0, 1.0 / 3.0, 1.0),
        ],
        _ => {
            let n = count.max(1);
            let cols = (n as f64).sqrt().ceil() as usize;
            let rows = ((n + cols - 1) / cols).max(1);
            let cw = 1.0 / (cols as f32);
            let ch = 1.0 / (rows as f32);
            let mut out = Vec::with_capacity(cols * rows);
            for r in 0..rows {
                for c in 0..cols {
                    out.push((c as f32 * cw, r as f32 * ch, cw, ch));
                }
            }
            out
        }
    }
}

pub fn compute_snap_rects(
    mode: &str,
    work_x: i32,
    work_y: i32,
    work_w: i32,
    work_h: i32,
    slot_indices: &[usize],
    custom_width: i32,
    custom_height: i32,
    gap_px: i32,
) -> Vec<(i32, i32, i32, i32)> {
    let work_w = work_w.max(320);
    let work_h = work_h.max(240);
    let gap = gap_px.clamp(0, 48);

    if mode == "custom_size" {
        let win_w = custom_width.max(320).min(work_w);
        let win_h = custom_height.max(240).min(work_h);
        let step_w = (win_w + gap).min(work_w).max(1);
        let step_h = (win_h + gap).min(work_h).max(1);
        let cols = ((work_w + gap) / step_w).max(1) as usize;
        let rows = ((work_h + gap) / step_h).max(1) as usize;
        let per_page = (cols * rows).max(1);
        return slot_indices
            .iter()
            .map(|&slot| {
                let slot_idx = slot % per_page;
                let cascade = ((slot / per_page) as i32) * 28;
                let row = (slot_idx / cols) as i32;
                let col = (slot_idx % cols) as i32;
                let x = (work_x + col * step_w + cascade).min(work_x + work_w - win_w);
                let y = (work_y + row * step_h + cascade).min(work_y + work_h - win_h);
                (x, y, win_w, win_h)
            })
            .collect();
    }

    let max_slot = slot_indices
        .iter()
        .copied()
        .max()
        .map(|m| m + 1)
        .unwrap_or(1)
        .max(slot_indices.len());
    let zones = snap_zone_normalized_rects(mode, max_slot);
    let zone_len = zones.len().max(1);
    let half_gap = gap / 2;
    let rem_gap = gap - half_gap;

    slot_indices
        .iter()
        .map(|&slot| {
            let zidx = slot % zone_len;
            let cascade = ((slot / zone_len) as i32) * 24;
            let (zx, zy, zw, zh) = zones[zidx];
            let mut x1 = work_x + (zx * work_w as f32).round() as i32;
            let mut y1 = work_y + (zy * work_h as f32).round() as i32;
            let mut x2 = work_x + ((zx + zw) * work_w as f32).round() as i32;
            let mut y2 = work_y + ((zy + zh) * work_h as f32).round() as i32;

            if gap > 0 {
                if zx > 0.001 {
                    x1 += half_gap;
                }
                if zx + zw < 0.999 {
                    x2 -= rem_gap;
                }
                if zy > 0.001 {
                    y1 += half_gap;
                }
                if zy + zh < 0.999 {
                    y2 -= rem_gap;
                }
            }

            let w = (x2 - x1).max(200);
            let h = (y2 - y1).max(150);
            let fx = (x1 + cascade).min(work_x + work_w - w).max(work_x);
            let fy = (y1 + cascade).min(work_y + work_h - h).max(work_y);
            (fx, fy, w, h)
        })
        .collect()
}

pub fn arrange_roblox_windows(
    pids: &[u32],
    pid_titles: &HashMap<u32, String>,
    pid_slots: &HashMap<u32, usize>,
    monitor_index: usize,
    mode: &str,
    custom_width: i32,
    custom_height: i32,
    gap_px: i32,
) -> usize {
    arrange_roblox_windows_with_rects(
        pids,
        pid_titles,
        pid_slots,
        &HashMap::new(),
        monitor_index,
        mode,
        custom_width,
        custom_height,
        gap_px,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn arrange_roblox_windows_with_rects(
    pids: &[u32],
    pid_titles: &HashMap<u32, String>,
    pid_slots: &HashMap<u32, usize>,
    pid_rects: &HashMap<u32, AccountWindowRect>,
    monitor_index: usize,
    mode: &str,
    custom_width: i32,
    custom_height: i32,
    gap_px: i32,
) -> usize {
    if pids.is_empty() {
        return 0;
    }
    let mut ctx = EnumVisibleCtx {
        target: pids.iter().copied().collect(),
        visible: HashSet::new(),
        best_by_pid: HashMap::new(),
    };
    let ptr = &mut ctx as *mut EnumVisibleCtx as LPARAM;
    unsafe {
        let _ = EnumWindows(Some(enum_window_cb), ptr);
    }

    let mut ordered = Vec::new();
    for &pid in pids {
        if let Some((_, hwnd_raw)) = ctx.best_by_pid.get(&pid) {
            ordered.push((pid, *hwnd_raw as HWND));
        }
    }
    if ordered.is_empty() {
        return 0;
    }

    let mut used_slots = HashSet::new();
    let mut auto_indices = Vec::new();
    for (i, &(pid, _)) in ordered.iter().enumerate() {
        if pid_rects.contains_key(&pid) {
            continue;
        }
        if let Some(&slot_one_based) = pid_slots.get(&pid) {
            let slot0 = slot_one_based.saturating_sub(1);
            used_slots.insert(slot0);
        } else {
            auto_indices.push(i);
        }
    }

    let mut slot_by_pos: HashMap<usize, usize> = HashMap::new();
    let mut next_free = 0usize;
    for (i, &(pid, _)) in ordered.iter().enumerate() {
        if pid_rects.contains_key(&pid) {
            continue;
        }
        if let Some(&slot_one_based) = pid_slots.get(&pid) {
            slot_by_pos.insert(i, slot_one_based.saturating_sub(1));
        } else {
            while used_slots.contains(&next_free) {
                next_free += 1;
            }
            used_slots.insert(next_free);
            slot_by_pos.insert(i, next_free);
            next_free += 1;
        }
    }

    let auto_positions: Vec<usize> = slot_by_pos.keys().copied().collect();
    let mut sorted_auto_positions = auto_positions;
    sorted_auto_positions.sort_unstable();
    let slot_indices: Vec<usize> = sorted_auto_positions
        .iter()
        .map(|pos| slot_by_pos[pos])
        .collect();

    let mons = list_monitors();
    let mon = &mons[monitor_index.min(mons.len().saturating_sub(1))];
    let snap_rects = if slot_indices.is_empty() {
        Vec::new()
    } else {
        compute_snap_rects(
            mode,
            mon.left,
            mon.top,
            mon.width,
            mon.height,
            &slot_indices,
            custom_width,
            custom_height,
            gap_px,
        )
    };
    let mut snap_by_pos: HashMap<usize, (i32, i32, i32, i32)> = HashMap::new();
    for (pos, rect) in sorted_auto_positions.into_iter().zip(snap_rects.into_iter()) {
        snap_by_pos.insert(pos, rect);
    }

    let mut arranged = 0usize;
    for (pos, (pid, hwnd)) in ordered.into_iter().enumerate() {
        let (x, y, w, h) = if let Some(custom) = pid_rects.get(&pid) {
            let target_mon = &mons[custom.monitor.min(mons.len().saturating_sub(1))];
            let w = custom.width.clamp(320, target_mon.width);
            let h = custom.height.clamp(240, target_mon.height);
            let x = (target_mon.left + custom.x)
                .clamp(target_mon.left, target_mon.left + target_mon.width - w);
            let y = (target_mon.top + custom.y)
                .clamp(target_mon.top, target_mon.top + target_mon.height - h);
            (x, y, w, h)
        } else if let Some(&rect) = snap_by_pos.get(&pos) {
            rect
        } else {
            continue;
        };

        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = MoveWindow(hwnd, x, y, w, h, 1);
            if let Some(title) = pid_titles.get(&pid) {
                let wt = to_wide_null(&format!("Roblox — {title}"));
                let _ = SetWindowTextW(hwnd, wt.as_ptr());
            }
        }
        arranged += 1;
    }
    arranged
}
