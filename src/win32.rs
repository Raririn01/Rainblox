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
use std::time::{Duration, SystemTime};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use regex::Regex;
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
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetProcessTimes, OpenProcess, ReleaseMutex, TerminateProcess, WaitForSingleObject,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, MoveWindow, SetWindowTextW, ShowWindow, SystemParametersInfoW, SPI_GETWORKAREA,
    SW_RESTORE, SW_SHOWNORMAL, WINDOWPLACEMENT,
};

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

pub fn check_internet() -> bool {
    let Ok(addrs) = "www.roblox.com:443".to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok() {
            return true;
        }
    }
    false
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

pub fn arrange_roblox_windows(
    pids: &[u32],
    pid_titles: &HashMap<u32, String>,
    monitor_index: usize,
    mode: &str,
    custom_width: i32,
    custom_height: i32,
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

    let mons = list_monitors();
    let mon = &mons[monitor_index.min(mons.len().saturating_sub(1))];
    let work_x = mon.left;
    let work_y = mon.top;
    let work_w = mon.width.max(320);
    let work_h = mon.height.max(240);

    let mut arranged = 0usize;
    if mode == "custom_size" {
        let win_w = custom_width.max(320).min(work_w);
        let win_h = custom_height.max(240).min(work_h);
        let cols = (work_w / win_w).max(1) as usize;
        let rows = (work_h / win_h).max(1) as usize;
        let per_page = (cols * rows).max(1);
        for (idx, (pid, hwnd)) in ordered.into_iter().enumerate() {
            let slot_idx = idx % per_page;
            let cascade = ((idx / per_page) as i32) * 28;
            let row = (slot_idx / cols) as i32;
            let col = (slot_idx % cols) as i32;
            let x = (work_x + col * win_w + cascade).min(work_x + work_w - win_w);
            let y = (work_y + row * win_h + cascade).min(work_y + work_h - win_h);
            unsafe {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = MoveWindow(hwnd, x, y, win_w, win_h, 1);
                if let Some(title) = pid_titles.get(&pid) {
                    let wt = to_wide_null(&format!("Roblox — {title}"));
                    let _ = SetWindowTextW(hwnd, wt.as_ptr());
                }
            }
            arranged += 1;
        }
        return arranged;
    }

    let n = ordered.len();
    let cols = (n as f64).sqrt().ceil() as usize;
    let rows = ((n + cols - 1) / cols).max(1);
    let cell_w = work_w / (cols as i32);
    let cell_h = work_h / (rows as i32);

    for (idx, (pid, hwnd)) in ordered.into_iter().enumerate() {
        let row = (idx / cols) as i32;
        let col = (idx % cols) as i32;
        let x = work_x + col * cell_w;
        let y = work_y + row * cell_h;
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = MoveWindow(hwnd, x, y, cell_w, cell_h, 1);
            if let Some(title) = pid_titles.get(&pid) {
                let wt = to_wide_null(&format!("Roblox — {title}"));
                let _ = SetWindowTextW(hwnd, wt.as_ptr());
            }
        }
        arranged += 1;
    }
    arranged
}
