use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::Serialize;

use crate::accounts::{AccountProfile, AccountStore, AccountWindowRect};
use crate::config::{
    build_player_protocol_uri, extract_private_server_code, redact_launch_uri, AppConfig,
    DEFAULT_PLACE_ID, DEFAULT_UNIVERSE_ID,
};
use crate::log_parser::{
    evaluate_loading_stall, list_roblox_player_logs, LogFileMetadata, LogStateParser,
};
use crate::roblox_api::{send_discord_webhook, RobloxApiError, RobloxAuthClient};
use crate::telemetry::{compute_health_score, compute_join_success_rate, HistoryEvent};
use crate::win32::{
    apply_eco_cpu_to_pids, apply_potato_textures, arrange_roblox_windows,
    arrange_roblox_windows_with_rects, capture_roblox_window_rect, check_internet,
    clear_roblox_shared_cookies, default_log_dir, dismiss_crash_handler_error_dialogs,
    find_roblox_player_exe, focus_roblox_pid, get_process_creation_time,
    get_roblox_error_dialogs, get_roblox_pids, get_roblox_ram_usage_by_pid,
    get_roblox_ram_usage_mb, get_system_resources, get_visible_roblox_window_pids, is_admin,
    is_roblox_pid_hung, kill_roblox_pid, launch_roblox_protocol, trim_roblox_memory,
    MultiInstanceGuard, RamTrimReport, SystemResourceInfo,
};

pub trait WatchdogHooks: Send + Sync {
    fn get_pids(&self) -> Vec<u32>;
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32>;
    fn get_pid_ctime(&self, pid: u32) -> Option<f64>;
    fn kill_pid(&self, pid: u32) -> Result<(), String>;
    fn launch_protocol(&self, uri: &str) -> Result<Option<u32>, String>;
    fn check_internet(&self) -> bool;
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError>;
    fn resolve_share_link(&self, cookie: &str, code: &str) -> (String, String);
    fn get_error_dialogs(&self, _candidate_pids: &[u32]) -> HashMap<u32, String> {
        HashMap::new()
    }
    fn dismiss_crash_dialogs(&self) -> Vec<(u32, String)> {
        Vec::new()
    }
    fn is_pid_hung(&self, _pid: u32) -> bool {
        false
    }
    fn focus_pid(&self, _pid: u32) -> bool {
        false
    }
    fn apply_eco_cpu(&self, _pids: &[u32], _mode: &str) -> usize {
        0
    }
    fn trim_memory(&self, _pids: &[u32]) -> RamTrimReport {
        RamTrimReport::default()
    }
    fn ensure_potato_textures(&self) -> Result<usize, String> {
        Ok(0)
    }
    fn tile_windows(
        &self,
        pids: &[u32],
        titles: &HashMap<u32, String>,
        pid_slots: &HashMap<u32, usize>,
        monitor_index: usize,
        mode: &str,
        width: i32,
        height: i32,
        gap_px: i32,
    ) -> usize;
    #[allow(clippy::too_many_arguments)]
    fn tile_windows_custom(
        &self,
        pids: &[u32],
        titles: &HashMap<u32, String>,
        pid_slots: &HashMap<u32, usize>,
        _pid_rects: &HashMap<u32, AccountWindowRect>,
        monitor_index: usize,
        mode: &str,
        width: i32,
        height: i32,
        gap_px: i32,
    ) -> usize {
        self.tile_windows(
            pids,
            titles,
            pid_slots,
            monitor_index,
            mode,
            width,
            height,
            gap_px,
        )
    }
    fn get_ram_by_pid(&self, _pids: &[u32]) -> HashMap<u32, u64> {
        HashMap::new()
    }
    fn system_resources(&self) -> SystemResourceInfo {
        SystemResourceInfo::default()
    }
    fn send_webhook(&self, url: &str, title: &str, desc: &str, color: u32);
    fn clear_cookies(&self) -> bool;
    fn clock_mono(&self) -> f64;
    fn wall_clock(&self) -> f64;
    fn sleep(&self, secs: f64);
    fn player_exe(&self) -> String;
}

pub struct LiveWatchdogHooks {
    auth: RobloxAuthClient,
    start_instant: Instant,
}

impl LiveWatchdogHooks {
    pub fn new(auth: RobloxAuthClient) -> Self {
        Self {
            auth,
            start_instant: Instant::now(),
        }
    }
}

impl WatchdogHooks for LiveWatchdogHooks {
    fn get_pids(&self) -> Vec<u32> {
        get_roblox_pids()
    }
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32> {
        get_visible_roblox_window_pids(candidate_pids)
    }
    fn get_pid_ctime(&self, pid: u32) -> Option<f64> {
        get_process_creation_time(pid)
    }
    fn kill_pid(&self, pid: u32) -> Result<(), String> {
        kill_roblox_pid(pid)
    }
    fn launch_protocol(&self, uri: &str) -> Result<Option<u32>, String> {
        launch_roblox_protocol(uri, true)
    }
    fn check_internet(&self) -> bool {
        check_internet()
    }
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        self.auth.fetch_auth_ticket(cookie)
    }
    fn resolve_share_link(&self, cookie: &str, code: &str) -> (String, String) {
        self.auth.resolve_share_link(cookie, code)
    }
    fn get_error_dialogs(&self, candidate_pids: &[u32]) -> HashMap<u32, String> {
        get_roblox_error_dialogs(candidate_pids)
    }
    fn dismiss_crash_dialogs(&self) -> Vec<(u32, String)> {
        dismiss_crash_handler_error_dialogs()
    }
    fn is_pid_hung(&self, pid: u32) -> bool {
        is_roblox_pid_hung(pid)
    }
    fn focus_pid(&self, pid: u32) -> bool {
        focus_roblox_pid(pid)
    }
    fn apply_eco_cpu(&self, pids: &[u32], mode: &str) -> usize {
        apply_eco_cpu_to_pids(pids, mode)
    }
    fn trim_memory(&self, pids: &[u32]) -> RamTrimReport {
        trim_roblox_memory(pids)
    }
    fn ensure_potato_textures(&self) -> Result<usize, String> {
        apply_potato_textures(None).map(|r| r.moved_entries)
    }
    fn tile_windows(
        &self,
        pids: &[u32],
        titles: &HashMap<u32, String>,
        pid_slots: &HashMap<u32, usize>,
        monitor_index: usize,
        mode: &str,
        width: i32,
        height: i32,
        gap_px: i32,
    ) -> usize {
        arrange_roblox_windows(
            pids,
            titles,
            pid_slots,
            monitor_index,
            mode,
            width,
            height,
            gap_px,
        )
    }
    fn tile_windows_custom(
        &self,
        pids: &[u32],
        titles: &HashMap<u32, String>,
        pid_slots: &HashMap<u32, usize>,
        pid_rects: &HashMap<u32, AccountWindowRect>,
        monitor_index: usize,
        mode: &str,
        width: i32,
        height: i32,
        gap_px: i32,
    ) -> usize {
        arrange_roblox_windows_with_rects(
            pids,
            titles,
            pid_slots,
            pid_rects,
            monitor_index,
            mode,
            width,
            height,
            gap_px,
        )
    }
    fn get_ram_by_pid(&self, pids: &[u32]) -> HashMap<u32, u64> {
        get_roblox_ram_usage_by_pid(pids)
    }
    fn system_resources(&self) -> SystemResourceInfo {
        get_system_resources()
    }
    fn send_webhook(&self, url: &str, title: &str, desc: &str, color: u32) {
        if !url.trim().is_empty() {
            let _ = send_discord_webhook(url, title, desc, color);
        }
    }
    fn clear_cookies(&self) -> bool {
        clear_roblox_shared_cookies(None)
    }
    fn clock_mono(&self) -> f64 {
        self.start_instant.elapsed().as_secs_f64()
    }
    fn wall_clock(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }
    fn sleep(&self, secs: f64) {
        if secs > 0.0 {
            thread::sleep(Duration::from_secs_f64(secs));
        }
    }
    fn player_exe(&self) -> String {
        find_roblox_player_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountSnapshot {
    pub account_id: String,
    pub label: String,
    pub username: String,
    pub display_name: String,
    pub user_id: String,
    pub enabled: bool,
    pub status: String,
    pub pid: Option<u32>,
    pub window_visible: bool,
    pub log_file: String,
    pub place_id: String,
    pub game_name: String,
    pub rejoin_count: u32,
    pub last_event: String,
    pub launch_uri: String,
    pub last_used_at: f64,
    pub group_tag: String,
    pub game_preset_id: String,
    pub join_mode: String,
    pub periodic_restart_min: u32,
    pub max_retries: u32,
    pub window_slot: Option<usize>,
    pub window_rect: Option<AccountWindowRect>,
    pub ram_mb: u64,
    pub disconnect_count: u32,
    pub launch_attempts: u32,
    pub join_success_count: u32,
    pub join_success_rate_pct: u8,
    pub health_score: u8,
    pub consecutive_failures: u32,
    pub fatal_paused: bool,
    pub next_rejoin_in_sec: Option<u64>,
    pub next_restart_in_sec: Option<u64>,
    pub last_error_message: String,
    pub last_error_status: String,
    pub last_error_at: String,
}

#[derive(Debug, Clone)]
pub struct CookieCheckItem {
    pub account_id: String,
    pub label: String,
    pub valid: bool,
    pub is_auth_error: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MultiWatchdogSnapshot {
    pub running: bool,
    pub paused_all: bool,
    pub overall_status: String,
    pub is_admin: bool,
    pub multi_lock_status: String,
    pub multi_lock_detail: String,
    pub player_exe: String,
    pub all_pids: Vec<u32>,
    pub visible_pids: Vec<u32>,
    pub total_roblox_ram_mb: u64,
    pub system_resources: SystemResourceInfo,
    pub latest_error_account_id: String,
    pub latest_error_account_label: String,
    pub latest_error_status: String,
    pub latest_error_message: String,
    pub latest_error_at: String,
    pub accounts: Vec<AccountSnapshot>,
}

struct AccountSlot {
    profile: AccountProfile,
    parser: LogStateParser,
    pid: Option<u32>,
    log_path: Option<PathBuf>,
    retired_logs: HashSet<PathBuf>,
    launch_btid: String,
    launched_wall: f64,
    status: String,
    last_event: String,
    last_redacted_uri: String,
    rejoin_count: u32,
    last_relaunch_at: Option<f64>,
    extra_cooldown_until: Option<f64>,
    tray_since: Option<f64>,
    hung_since: Option<f64>,
    error_dialog_since: Option<f64>,
    pending_relaunch_reason: Option<String>,
    offline_logged: bool,
    admin_warned: bool,
    auth_failed: bool,
    fatal_paused: bool,
    consecutive_failures: u32,
    in_game_since: Option<f64>,
    was_game_loaded: bool,
    ram_mb: u64,
    disconnect_count: u32,
    launch_attempts: u32,
    join_success_count: u32,
    counted_join_for_launch: bool,
    threshold_alerted: bool,
    last_error_message: String,
    last_error_status: String,
    last_error_at: String,
    last_error_wall: f64,
}

impl AccountSlot {
    fn new(profile: AccountProfile, now: f64) -> Self {
        let status = if profile.enabled {
            "STOPPED".to_string()
        } else {
            "DISABLED".to_string()
        };
        let last_event = if profile.enabled {
            "Ready".to_string()
        } else {
            "Disabled by user".to_string()
        };
        Self {
            profile,
            parser: LogStateParser::new(now),
            pid: None,
            log_path: None,
            retired_logs: HashSet::new(),
            launch_btid: String::new(),
            launched_wall: 0.0,
            status,
            last_event,
            last_redacted_uri: String::new(),
            rejoin_count: 0,
            last_relaunch_at: None,
            extra_cooldown_until: None,
            tray_since: None,
            hung_since: None,
            error_dialog_since: None,
            pending_relaunch_reason: None,
            offline_logged: false,
            admin_warned: false,
            auth_failed: false,
            fatal_paused: false,
            consecutive_failures: 0,
            in_game_since: None,
            was_game_loaded: false,
            ram_mb: 0,
            disconnect_count: 0,
            launch_attempts: 0,
            join_success_count: 0,
            counted_join_for_launch: false,
            threshold_alerted: false,
            last_error_message: String::new(),
            last_error_status: String::new(),
            last_error_at: String::new(),
            last_error_wall: 0.0,
        }
    }
}

fn summarize_dialog_text(raw: &str) -> String {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() > 96 {
        let head: String = normalized.chars().take(96).collect();
        format!("{head}...")
    } else {
        normalized
    }
}

pub type CookieGetter = Arc<dyn Fn(&AccountProfile) -> Result<String, String> + Send + Sync>;
pub type LogSink = Arc<dyn Fn(&str) + Send + Sync>;
pub type HistorySink = Arc<dyn Fn(HistoryEvent) + Send + Sync>;

pub struct WatchdogEngine {
    pub config: AppConfig,
    hooks: Arc<dyn WatchdogHooks>,
    cookie_getter: CookieGetter,
    multi_guard: Arc<MultiInstanceGuard>,
    log_dir: PathBuf,
    post_kill_delay_sec: f64,
    on_log: Option<LogSink>,
    on_profile_updated: Option<Arc<dyn Fn(&[AccountProfile]) + Send + Sync>>,
    on_history: Option<HistorySink>,
    slots: Vec<AccountSlot>,
    running: bool,
    paused_all: bool,
    last_any_launch_at: Option<f64>,
    last_pids: Vec<u32>,
    last_visible_pids: Vec<u32>,
    eco_applied_pids: HashSet<u32>,
    last_eco_mode: String,
    last_ram_trim_at: Option<f64>,
    last_potato_exe_checked: String,
}

impl WatchdogEngine {
    pub fn new(
        config: AppConfig,
        accounts: Vec<AccountProfile>,
        hooks: Arc<dyn WatchdogHooks>,
        cookie_getter: CookieGetter,
        multi_guard: Arc<MultiInstanceGuard>,
        log_dir: Option<PathBuf>,
        post_kill_delay_sec: f64,
    ) -> Self {
        let now = hooks.clock_mono();
        let slots = accounts
            .into_iter()
            .map(|p| AccountSlot::new(p, now))
            .collect();
        let eco_mode_init = config.eco_cpu_mode.clone();
        Self {
            config,
            hooks,
            cookie_getter,
            multi_guard,
            log_dir: log_dir.unwrap_or_else(default_log_dir),
            post_kill_delay_sec,
            on_log: None,
            on_profile_updated: None,
            on_history: None,
            slots,
            running: false,
            paused_all: false,
            last_any_launch_at: None,
            last_pids: Vec::new(),
            last_visible_pids: Vec::new(),
            eco_applied_pids: HashSet::new(),
            last_eco_mode: eco_mode_init,
            last_ram_trim_at: None,
            last_potato_exe_checked: String::new(),
        }
    }

    pub fn set_callbacks(
        &mut self,
        on_log: Option<LogSink>,
        on_profile_updated: Option<Arc<dyn Fn(&[AccountProfile]) + Send + Sync>>,
    ) {
        self.on_log = on_log;
        self.on_profile_updated = on_profile_updated;
    }

    pub fn set_history_sink(&mut self, on_history: Option<HistorySink>) {
        self.on_history = on_history;
    }

    pub fn set_running(&mut self, running: bool) {
        self.running = running;
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn pause_all(&mut self) {
        self.paused_all = true;
        self.emit_log("Paused all Auto-Rejoin timers.");
    }

    pub fn resume_all(&mut self) {
        self.paused_all = false;
        for slot in &mut self.slots {
            if slot.profile.enabled && slot.status == "PAUSED_ALL" {
                slot.status = if slot.pid.is_some() {
                    "JOINING".to_string()
                } else {
                    "STOPPED".to_string()
                };
                slot.last_event = "Resumed by user".to_string();
            }
        }
        self.emit_log("Resumed Auto-Rejoin for all active accounts.");
    }

    pub fn is_paused_all(&self) -> bool {
        self.paused_all
    }

    pub fn accounts(&self) -> Vec<AccountProfile> {
        self.slots.iter().map(|s| s.profile.clone()).collect()
    }

    pub fn update_config(&mut self, cfg: AppConfig) {
        if cfg.eco_cpu_mode != self.last_eco_mode {
            self.eco_applied_pids.clear();
        }
        if !cfg.potato_textures {
            self.last_potato_exe_checked.clear();
        }
        self.config = cfg;
    }

    pub fn set_accounts(&mut self, accounts: Vec<AccountProfile>) {
        let now = self.hooks.clock_mono();
        let mut existing: HashMap<String, AccountSlot> = self
            .slots
            .drain(..)
            .map(|s| (s.profile.account_id.clone(), s))
            .collect();
        let mut new_slots = Vec::with_capacity(accounts.len());
        for acc in accounts {
            if let Some(mut prev) = existing.remove(&acc.account_id) {
                let was_disabled = !prev.profile.enabled;
                let cookie_changed = prev.profile.encrypted_cookie != acc.encrypted_cookie;
                prev.profile = acc;
                if cookie_changed {
                    prev.auth_failed = false;
                }
                if !prev.profile.enabled {
                    prev.status = "DISABLED".to_string();
                    prev.last_event = "Disabled by user".to_string();
                    prev.error_dialog_since = None;
                    prev.pending_relaunch_reason = None;
                } else if was_disabled {
                    prev.fatal_paused = false;
                    prev.extra_cooldown_until = None;
                    prev.error_dialog_since = None;
                    prev.pending_relaunch_reason = None;
                    if prev.pid.is_none() {
                        prev.status = "STOPPED".to_string();
                        prev.last_event = "Ready".to_string();
                    }
                }
                new_slots.push(prev);
            } else {
                new_slots.push(AccountSlot::new(acc, now));
            }
        }
        self.slots = new_slots;
    }

    fn emit_log(&self, msg: &str) {
        if let Some(ref sink) = self.on_log {
            sink(msg);
        }
    }

    fn persist_profiles(&self) {
        if let Some(ref cb) = self.on_profile_updated {
            let list: Vec<AccountProfile> = self.slots.iter().map(|s| s.profile.clone()).collect();
            cb(&list);
        }
    }

    fn emit_history_for_slot(
        &self,
        slot: &AccountSlot,
        event_type: &str,
        status: &str,
        detail: &str,
    ) {
        let Some(ref sink) = self.on_history else {
            return;
        };
        let (target_pid, _, _) = self.slot_target(slot);
        let place_id = if !slot.parser.info.place_id.is_empty() {
            slot.parser.info.place_id.clone()
        } else {
            target_pid
        };
        let game_name = self.resolve_game_name(&place_id, &slot.profile.game_preset_id);
        let now_dt = Local::now();
        sink(HistoryEvent {
            timestamp: now_dt.to_rfc3339(),
            date: now_dt.format("%Y-%m-%d").to_string(),
            account_id: slot.profile.account_id.clone(),
            account_label: slot.profile.label(),
            username: slot.profile.username.clone(),
            group_tag: slot.profile.group_tag.clone(),
            game_name,
            place_id,
            event_type: event_type.to_string(),
            status: status.to_string(),
            detail: detail.to_string(),
            ram_mb: slot.ram_mb,
        });
    }

    fn record_slot_error(&mut self, idx: usize, status: &str, msg: &str) {
        let wall = self.hooks.wall_clock();
        let ts = Local::now().format("%H:%M:%S").to_string();
        let slot = &mut self.slots[idx];
        slot.last_error_status = status.to_string();
        slot.last_error_message = msg.to_string();
        slot.last_error_at = ts;
        slot.last_error_wall = wall;
    }

    fn active_session_count(&self, exclude_idx: Option<usize>) -> usize {
        self.slots
            .iter()
            .enumerate()
            .filter(|(i, s)| {
                if Some(*i) == exclude_idx {
                    return false;
                }
                s.pid.is_some()
                    || matches!(
                        s.status.as_str(),
                        "IN_GAME" | "LAUNCHING" | "JOINING" | "TELEPORTING"
                    )
            })
            .count()
    }

    fn notify_webhook(&self, title: &str, desc: &str, color: u32) {
        let url = self.config.discord_webhook_url.trim().to_string();
        if url.is_empty() {
            return;
        }
        let hooks = Arc::clone(&self.hooks);
        let t = title.to_string();
        let d = desc.to_string();
        thread::spawn(move || {
            hooks.send_webhook(&url, &t, &d, color);
        });
    }

    fn resolve_game_name(&self, place_id: &str, preset_id: &str) -> String {
        if !preset_id.trim().is_empty() {
            if let Some(p) = self
                .config
                .game_presets
                .iter()
                .find(|p| p.preset_id == preset_id)
            {
                return p.name.clone();
            }
        }
        if let Some(p) = self
            .config
            .game_presets
            .iter()
            .find(|p| p.place_id == place_id)
        {
            return p.name.clone();
        }
        if place_id == self.config.place_id && !self.config.game_name.trim().is_empty() {
            return self.config.game_name.clone();
        }
        format!("Place {place_id}")
    }

    fn slot_target(&self, slot: &AccountSlot) -> (String, String, String) {
        let preset = if !slot.profile.game_preset_id.trim().is_empty() {
            self.config
                .game_presets
                .iter()
                .find(|p| p.preset_id == slot.profile.game_preset_id.trim())
        } else {
            None
        };
        let place_id = if !slot.profile.place_id.trim().is_empty() {
            slot.profile.place_id.trim().to_string()
        } else if let Some(pr) = preset {
            if !pr.place_id.trim().is_empty() {
                pr.place_id.trim().to_string()
            } else {
                self.config.place_id.clone()
            }
        } else if !self.config.place_id.trim().is_empty() {
            self.config.place_id.trim().to_string()
        } else {
            DEFAULT_PLACE_ID.to_string()
        };

        let ps_candidate = if !slot.profile.private_server_url.trim().is_empty() {
            slot.profile.private_server_url.trim().to_string()
        } else if let Some(pr) = preset {
            if !pr.private_server_url.trim().is_empty() {
                pr.private_server_url.trim().to_string()
            } else {
                self.config.private_server_url.trim().to_string()
            }
        } else {
            self.config.private_server_url.trim().to_string()
        };

        let job_candidate = slot.profile.job_id.trim().to_string();
        match slot.profile.join_mode.trim().to_ascii_lowercase().as_str() {
            "public" => (place_id, String::new(), String::new()),
            "private" => (place_id, ps_candidate, String::new()),
            "job" => (place_id, String::new(), job_candidate),
            _ => (place_id, ps_candidate, job_candidate),
        }
    }

    fn slot_timing(&self, slot: &AccountSlot) -> (f64, f64, f64, f64) {
        let disc = slot
            .profile
            .disconnect_grace_sec
            .unwrap_or(self.config.disconnect_grace_sec)
            .max(1) as f64;
        let tp = slot
            .profile
            .teleport_grace_sec
            .unwrap_or(self.config.teleport_grace_sec)
            .max(1) as f64;
        let cd = slot
            .profile
            .relaunch_cooldown_sec
            .unwrap_or(self.config.relaunch_cooldown_sec)
            .max(1) as f64;
        let jt = slot
            .profile
            .join_timeout_sec
            .unwrap_or(self.config.join_timeout_sec)
            .max(1) as f64;
        (disc, tp, cd, jt)
    }

    fn cooldown_remaining(&self, slot: &AccountSlot, now: f64) -> f64 {
        let normal_rem = slot
            .last_relaunch_at
            .map(|last| {
                let (_, _, cd, _) = self.slot_timing(slot);
                (cd - (now - last)).max(0.0)
            })
            .unwrap_or(0.0);
        let extra_rem = slot
            .extra_cooldown_until
            .map(|until| (until - now).max(0.0))
            .unwrap_or(0.0);
        normal_rem.max(extra_rem)
    }

    fn stagger_remaining(&self, now: f64) -> f64 {
        let Some(last) = self.last_any_launch_at else {
            return 0.0;
        };
        let stagger = self.config.launch_stagger_sec as f64;
        (stagger - (now - last)).max(0.0)
    }

    fn pick_pid_for_meta(
        meta: &LogFileMetadata,
        unclaimed_pids: &[u32],
        pid_ctimes: &HashMap<u32, Option<f64>>,
        allow_fallback_without_ctime: bool,
    ) -> Option<u32> {
        let target_ts = meta.created_utc.unwrap_or(meta.mtime);
        let mut best_pid: Option<u32> = None;
        let max_diff = if meta.is_closed { 3.0f64 } else { 45.0f64 };
        let mut best_diff = max_diff;
        for &pid in unclaimed_pids {
            if let Some(Some(ctime)) = pid_ctimes.get(&pid) {
                if target_ts < *ctime - 3.0 {
                    continue;
                }
                let diff = (target_ts - *ctime).max(0.0);
                if diff <= best_diff {
                    best_diff = diff;
                    best_pid = Some(pid);
                }
            }
        }
        if best_pid.is_none()
            && !meta.is_closed
            && allow_fallback_without_ctime
            && unclaimed_pids.len() == 1
            && pid_ctimes.get(&unclaimed_pids[0]).copied().flatten().is_none()
        {
            return Some(unclaimed_pids[0]);
        }
        best_pid
    }

    fn build_global_pid_meta_map(
        pids: &[u32],
        pid_ctimes: &HashMap<u32, Option<f64>>,
        log_metas: &[LogFileMetadata],
        claimed_logs: &HashSet<PathBuf>,
    ) -> HashMap<u32, usize> {
        let mut candidates: Vec<(u8, f64, u32, usize)> = Vec::new();
        for &pid in pids {
            let Some(Some(ctime)) = pid_ctimes.get(&pid) else {
                continue;
            };
            for (meta_idx, meta) in log_metas.iter().enumerate() {
                let resolved =
                    std::fs::canonicalize(&meta.path).unwrap_or_else(|_| meta.path.clone());
                if claimed_logs.contains(&resolved) {
                    continue;
                }
                let target_ts = meta.created_utc.unwrap_or(meta.mtime);
                if target_ts < *ctime - 3.0 {
                    continue;
                }
                let diff = (target_ts - *ctime).max(0.0);
                if meta.is_closed && diff > 3.0 {
                    continue;
                }
                if !meta.is_closed && diff > 45.0 {
                    continue;
                }
                let closed_rank = if meta.is_closed { 1u8 } else { 0u8 };
                candidates.push((closed_rank, diff, pid, meta_idx));
            }
        }
        candidates.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| b.2.cmp(&a.2))
        });

        let mut used_pids = HashSet::new();
        let mut used_metas = HashSet::new();
        let mut pid_to_meta = HashMap::new();
        for (_, _, pid, meta_idx) in candidates {
            if used_pids.insert(pid) && used_metas.insert(meta_idx) {
                pid_to_meta.insert(pid, meta_idx);
            }
        }
        pid_to_meta
    }

    fn find_duplicate_pids_for_uid(
        &self,
        uid: &str,
        keep_pid: Option<u32>,
        live_pids: &[u32],
        log_metas: &[LogFileMetadata],
    ) -> Vec<u32> {
        if uid.is_empty() || live_pids.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut all_bound_pids = HashSet::new();
        let mut claimed_logs = HashSet::new();
        let mut active_btids = HashSet::new();

        for s in &self.slots {
            if let Some(p) = s.pid {
                all_bound_pids.insert(p);
            }
            if let Some(ref lp) = s.log_path {
                claimed_logs.insert(std::fs::canonicalize(lp).unwrap_or_else(|_| lp.clone()));
            }
            if !s.launch_btid.is_empty() {
                active_btids.insert(s.launch_btid.clone());
            }
        }
        for meta in log_metas {
            if !meta.btid.is_empty() && active_btids.contains(&meta.btid) {
                claimed_logs.insert(
                    std::fs::canonicalize(&meta.path).unwrap_or_else(|_| meta.path.clone()),
                );
            }
        }

        let unclaimed_pids: Vec<u32> = live_pids
            .iter()
            .copied()
            .filter(|p| Some(*p) != keep_pid && !all_bound_pids.contains(p))
            .collect();
        let pid_ctimes: HashMap<u32, Option<f64>> = unclaimed_pids
            .iter()
            .map(|&p| (p, self.hooks.get_pid_ctime(p)))
            .collect();
        let global_map =
            Self::build_global_pid_meta_map(&unclaimed_pids, &pid_ctimes, log_metas, &claimed_logs);

        for &pid in live_pids {
            if Some(pid) == keep_pid {
                continue;
            }
            if let Some(slot) = self.slots.iter().find(|s| s.pid == Some(pid)) {
                if slot.profile.user_id == uid {
                    out.push(pid);
                    continue;
                }
                // Only treat another slot's PID as duplicate if that slot's OWN bound log
                // explicitly shows it logged in as `uid` (actual shared-cookie mix-up).
                if let Some(ref lp) = slot.log_path {
                    let resolved = std::fs::canonicalize(lp).unwrap_or_else(|_| lp.clone());
                    let confirmed_mixup = log_metas.iter().any(|m| {
                        let mp = std::fs::canonicalize(&m.path).unwrap_or_else(|_| m.path.clone());
                        mp == resolved && m.rbxuid == uid && !m.is_closed
                    });
                    if confirmed_mixup {
                        out.push(pid);
                    }
                }
                continue;
            }
            let mapped_to_same = global_map
                .get(&pid)
                .and_then(|&idx| log_metas.get(idx))
                .is_some_and(|m| m.rbxuid == uid && !m.is_closed);
            if mapped_to_same {
                out.push(pid);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn is_pid_settled(&self, pid: u32, wall_now: f64) -> bool {
        if let Some(slot) = self.slots.iter().find(|s| s.pid == Some(pid)) {
            if slot.status != "IN_GAME" {
                return false;
            }
            if slot.parser.info.game_loaded || slot.launched_wall == 0.0 {
                return true;
            }
            return (wall_now - slot.launched_wall) >= 25.0;
        }
        match self.hooks.get_pid_ctime(pid) {
            Some(ctime) => (wall_now - ctime) >= 30.0,
            None => true,
        }
    }

    fn sweep_duplicate_pids_for_slot(
        &mut self,
        idx: usize,
        keep_pid: Option<u32>,
        log_metas: &[LogFileMetadata],
    ) {
        let uid = self.slots[idx].profile.user_id.clone();
        if uid.is_empty() {
            return;
        }
        let live_pids = self.hooks.get_pids();
        let dups = self.find_duplicate_pids_for_uid(&uid, keep_pid, &live_pids, log_metas);
        if dups.is_empty() {
            return;
        }
        let lbl = self.slots[idx].profile.label();
        for dup_pid in dups {
            if self.hooks.kill_pid(dup_pid).is_ok() {
                self.emit_log(&format!(
                    "[{lbl}] Closed duplicate/orphaned window PID {dup_pid} to prevent Error 273 loop."
                ));
            }
            for s in &mut self.slots {
                if s.pid == Some(dup_pid) {
                    if let Some(lp) = s.log_path.take() {
                        let resolved = std::fs::canonicalize(&lp).unwrap_or(lp);
                        s.retired_logs.insert(resolved);
                    }
                    s.pid = None;
                    s.tray_since = None;
                    s.hung_since = None;
                    s.error_dialog_since = None;
                    s.launch_btid.clear();
                    s.launched_wall = 0.0;
                }
            }
        }
    }

    fn reconcile_bindings(
        &mut self,
        live_pids: &[u32],
        log_metas: &[LogFileMetadata],
        now: f64,
    ) {
        let live_set: HashSet<u32> = live_pids.iter().copied().collect();
        for slot in &mut self.slots {
            if let Some(pid) = slot.pid {
                if !live_set.contains(&pid) {
                    if let Some(ref lp) = slot.log_path {
                        let resolved = std::fs::canonicalize(lp).unwrap_or_else(|_| lp.clone());
                        slot.retired_logs.insert(resolved);
                    }
                    slot.log_path = None;
                    slot.pid = None;
                    slot.tray_since = None;
                    slot.hung_since = None;
                    slot.error_dialog_since = None;
                    slot.launch_btid.clear();
                    slot.launched_wall = 0.0;
                }
            }
        }

        let claimed_pids: HashSet<u32> = self.slots.iter().filter_map(|s| s.pid).collect();
        let mut claimed_logs: HashSet<PathBuf> = self
            .slots
            .iter()
            .filter_map(|s| {
                s.log_path
                    .as_ref()
                    .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
            })
            .collect();

        let mut unclaimed_pids: Vec<u32> = live_pids
            .iter()
            .copied()
            .filter(|p| !claimed_pids.contains(p))
            .collect();
        let pid_ctimes: HashMap<u32, Option<f64>> = unclaimed_pids
            .iter()
            .map(|&p| (p, self.hooks.get_pid_ctime(p)))
            .collect();

        let global_pid_to_meta =
            Self::build_global_pid_meta_map(&unclaimed_pids, &pid_ctimes, log_metas, &claimed_logs);
        let mut meta_to_global_pid: HashMap<usize, u32> = HashMap::new();
        for (&pid, &meta_idx) in &global_pid_to_meta {
            meta_to_global_pid.insert(meta_idx, pid);
        }

        // 1. Bind by launch_btid
        for slot in &mut self.slots {
            if slot.log_path.is_some() || slot.launch_btid.is_empty() {
                continue;
            }
            for (meta_idx, meta) in log_metas.iter().enumerate() {
                let resolved = std::fs::canonicalize(&meta.path).unwrap_or_else(|_| meta.path.clone());
                if claimed_logs.contains(&resolved) || slot.retired_logs.contains(&resolved) {
                    continue;
                }
                if meta.btid == slot.launch_btid {
                    slot.log_path = Some(meta.path.clone());
                    slot.parser.reset(now, "UNKNOWN");
                    claimed_logs.insert(resolved);
                    if slot.pid.is_none() && !unclaimed_pids.is_empty() {
                        if let Some(&gpid) = meta_to_global_pid.get(&meta_idx) {
                            if unclaimed_pids.contains(&gpid) {
                                slot.pid = Some(gpid);
                                unclaimed_pids.retain(|&x| x != gpid);
                                break;
                            }
                        }
                        if let Some(bpid) = Self::pick_pid_for_meta(
                            meta,
                            &unclaimed_pids,
                            &pid_ctimes,
                            false,
                        ) {
                            let belongs_elsewhere = global_pid_to_meta
                                .get(&bpid)
                                .and_then(|&other_idx| log_metas.get(other_idx))
                                .is_some_and(|m| {
                                    !m.rbxuid.is_empty()
                                        && !slot.profile.user_id.is_empty()
                                        && m.rbxuid != slot.profile.user_id
                                });
                            if !belongs_elsewhere {
                                slot.pid = Some(bpid);
                                unclaimed_pids.retain(|&x| x != bpid);
                            }
                        }
                    }
                    break;
                }
            }
        }

        // 2. Bind by authenticated rbxuid using global closest-pair first
        for slot in &mut self.slots {
            if slot.log_path.is_some() || slot.profile.user_id.is_empty() {
                continue;
            }
            if slot.pid.is_some() {
                for meta in log_metas {
                    let resolved =
                        std::fs::canonicalize(&meta.path).unwrap_or_else(|_| meta.path.clone());
                    if claimed_logs.contains(&resolved) || slot.retired_logs.contains(&resolved) {
                        continue;
                    }
                    if meta.rbxuid != slot.profile.user_id || meta.is_closed {
                        continue;
                    }
                    let log_ts = meta.created_utc.unwrap_or(meta.mtime);
                    if slot.launched_wall > 0.0 && log_ts < slot.launched_wall - 10.0 {
                        continue;
                    }
                    slot.log_path = Some(meta.path.clone());
                    slot.parser.reset(now, "UNKNOWN");
                    claimed_logs.insert(resolved);
                    break;
                }
                continue;
            }

            if slot.launched_wall == 0.0 && !unclaimed_pids.is_empty() {
                // Global closest-pair candidates whose rbxuid matches this account (newest first)
                let mut best_global: Option<(f64, u32, usize)> = None;
                for &pid in &unclaimed_pids {
                    let Some(&meta_idx) = global_pid_to_meta.get(&pid) else {
                        continue;
                    };
                    let meta = &log_metas[meta_idx];
                    if meta.is_closed || meta.rbxuid != slot.profile.user_id {
                        continue;
                    }
                    let resolved =
                        std::fs::canonicalize(&meta.path).unwrap_or_else(|_| meta.path.clone());
                    if claimed_logs.contains(&resolved) || slot.retired_logs.contains(&resolved) {
                        continue;
                    }
                    let ts = meta.created_utc.unwrap_or(meta.mtime);
                    let replace = best_global.is_none_or(|(prev_ts, _, _)| ts > prev_ts);
                    if replace {
                        best_global = Some((ts, pid, meta_idx));
                    }
                }
                if let Some((_, bpid, meta_idx)) = best_global {
                    let meta = &log_metas[meta_idx];
                    let resolved =
                        std::fs::canonicalize(&meta.path).unwrap_or_else(|_| meta.path.clone());
                    slot.pid = Some(bpid);
                    slot.log_path = Some(meta.path.clone());
                    slot.parser.reset(now, "UNKNOWN");
                    unclaimed_pids.retain(|&x| x != bpid);
                    claimed_logs.insert(resolved);
                    continue;
                }

                // Only when no unclaimed PID has a creation time, fall back cautiously to newest non-closed log
                let has_any_ctime = unclaimed_pids
                    .iter()
                    .any(|p| pid_ctimes.get(p).copied().flatten().is_some());
                if !has_any_ctime {
                    for (idx, meta) in log_metas.iter().enumerate() {
                        if meta.is_closed || meta.rbxuid != slot.profile.user_id {
                            continue;
                        }
                        let resolved =
                            std::fs::canonicalize(&meta.path).unwrap_or_else(|_| meta.path.clone());
                        if claimed_logs.contains(&resolved) || slot.retired_logs.contains(&resolved) {
                            continue;
                        }
                        let allow_fb = idx < (live_pids.len() + 2).max(4);
                        if let Some(bpid) =
                            Self::pick_pid_for_meta(meta, &unclaimed_pids, &pid_ctimes, allow_fb)
                        {
                            slot.pid = Some(bpid);
                            slot.log_path = Some(meta.path.clone());
                            slot.parser.reset(now, "UNKNOWN");
                            unclaimed_pids.retain(|&x| x != bpid);
                            claimed_logs.insert(resolved);
                            break;
                        }
                    }
                }
            }
        }

        // 3. Fallback for Watchdog-launched processes without BTId/rbxuid yet
        for slot in &mut self.slots {
            if slot.log_path.is_some() || slot.pid.is_none() || slot.launched_wall <= 0.0 {
                continue;
            }
            for meta in log_metas {
                if meta.is_closed {
                    continue;
                }
                let resolved = std::fs::canonicalize(&meta.path).unwrap_or_else(|_| meta.path.clone());
                if claimed_logs.contains(&resolved) || slot.retired_logs.contains(&resolved) {
                    continue;
                }
                let log_ts = meta.created_utc.unwrap_or(meta.mtime);
                if log_ts < slot.launched_wall - 5.0 {
                    continue;
                }
                if !meta.btid.is_empty()
                    && !slot.launch_btid.is_empty()
                    && meta.btid != slot.launch_btid
                {
                    continue;
                }
                if !meta.rbxuid.is_empty()
                    && !slot.profile.user_id.is_empty()
                    && meta.rbxuid != slot.profile.user_id
                {
                    continue;
                }
                slot.log_path = Some(meta.path.clone());
                slot.parser.reset(now, "UNKNOWN");
                claimed_logs.insert(resolved);
                break;
            }
        }
    }

    fn ensure_multi_guard(&self) {
        if self.config.enable_multi_instance {
            let (st, _) = self.multi_guard.status();
            if st == "DISABLED" {
                let (new_st, detail) = self.multi_guard.acquire();
                self.emit_log(&format!("Multi-instance guard: {new_st} — {detail}"));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trigger_slot_relaunch(
        &mut self,
        idx: usize,
        reason: &str,
        now: f64,
        force_kill: bool,
        bypass_cooldown: bool,
        bypass_stagger: bool,
        place_id_override: &str,
        ps_override: &str,
    ) -> bool {
        if !self.slots[idx].profile.enabled {
            self.slots[idx].status = "DISABLED".to_string();
            self.slots[idx].last_event = "Disabled by user".to_string();
            return false;
        }
        if self.config.require_internet && !self.hooks.check_internet() {
            self.slots[idx].status = "OFFLINE".to_string();
            self.slots[idx].last_event = "Waiting for internet connection".to_string();
            if !self.slots[idx].offline_logged {
                let lbl = self.slots[idx].profile.label();
                self.emit_log(&format!("[{lbl}] Offline: waiting for connection before rejoining..."));
                self.slots[idx].offline_logged = true;
            }
            return false;
        }
        self.slots[idx].offline_logged = false;

        if !bypass_cooldown {
            let rem = self.cooldown_remaining(&self.slots[idx], now);
            if rem > 0.0 {
                self.slots[idx].status = "COOLDOWN".to_string();
                self.slots[idx].last_event = format!("{reason} (cooldown {}s)", rem as u64);
                return false;
            }
        }

        if !bypass_stagger {
            let stag = self.stagger_remaining(now);
            if stag > 0.0 {
                self.slots[idx].status = "QUEUED".to_string();
                self.slots[idx].last_event = format!("{reason} (stagger {}s)", stag as u64);
                return false;
            }
        }

        let max_retries = self.slots[idx].profile.max_retries;
        if !bypass_cooldown && max_retries > 0 && self.slots[idx].consecutive_failures >= max_retries {
            self.slots[idx].profile.enabled = false;
            self.slots[idx].fatal_paused = true;
            self.slots[idx].status = "MAX_RETRIES".to_string();
            let err_msg = format!("Paused: reached max retries ({max_retries}) — {reason}");
            self.slots[idx].last_event = err_msg.clone();
            self.record_slot_error(idx, "MAX_RETRIES", &err_msg);
            let lbl = self.slots[idx].profile.label();
            self.emit_log(&format!(
                "[{lbl}] Auto-paused after {max_retries} consecutive rejoin attempts."
            ));
            let slot_clone = &self.slots[idx];
            self.emit_history_for_slot(slot_clone, "FATAL_ERROR", "MAX_RETRIES", &err_msg);
            if self.config.discord_alerts.notify_on_fatal_error {
                self.notify_webhook(
                    &format!("Auto-Paused: {lbl}"),
                    &format!("Reached max retries ({max_retries}) on reason: {reason}"),
                    0xEF4444,
                );
            }
            self.persist_profiles();
            return false;
        }

        if self.config.safe_mode_enabled && !bypass_cooldown {
            let active_now = self.active_session_count(Some(idx));
            let cap = self.config.safe_mode_max_concurrent.max(1);
            if active_now >= cap {
                self.slots[idx].status = "QUEUED".to_string();
                let q_msg = format!("Safe Mode cap ({active_now}/{cap}) — waiting slot");
                self.slots[idx].last_event = q_msg.clone();
                if self.config.discord_alerts.notify_on_safe_mode_limit {
                    let lbl = self.slots[idx].profile.label();
                    self.notify_webhook(
                        &format!("Safe Mode Cap: {lbl}"),
                        &q_msg,
                        0xF59E0B,
                    );
                }
                return false;
            }
        }

        self.ensure_multi_guard();

        let (mut place_id, mut ps_url, mut job_id) = self.slot_target(&self.slots[idx]);
        if !place_id_override.trim().is_empty() {
            place_id = place_id_override.trim().to_string();
        }
        if !ps_override.trim().is_empty() {
            ps_url = ps_override.trim().to_string();
            job_id.clear();
        }

        let profile_clone = self.slots[idx].profile.clone();
        let lbl = profile_clone.label();
        let cookie = match (self.cookie_getter)(&profile_clone) {
            Ok(c) => c,
            Err(e) => {
                self.slots[idx].auth_failed = true;
                self.slots[idx].status = "AUTH_ERROR".to_string();
                self.slots[idx].last_event = e.clone();
                self.record_slot_error(idx, "AUTH_ERROR", &e);
                return false;
            }
        };

        let mut resolved_code = String::new();
        let lower_ps = ps_url.to_ascii_lowercase();
        if lower_ps.contains("/share") && lower_ps.contains("code=") {
            let share_code = extract_private_server_code(&ps_url);
            if !share_code.is_empty() {
                let (res_pid, res_code) = self.hooks.resolve_share_link(&cookie, &share_code);
                if !res_pid.is_empty() && res_pid.chars().all(|c| c.is_ascii_digit()) {
                    place_id = res_pid;
                }
                if !res_code.is_empty() {
                    resolved_code = res_code;
                }
            }
        }

        let ticket = match self.hooks.fetch_auth_ticket(&cookie) {
            Ok(t) => t,
            Err(RobloxApiError::Auth(msg)) => {
                self.slots[idx].auth_failed = true;
                self.slots[idx].status = "AUTH_ERROR".to_string();
                self.slots[idx].last_event = msg.clone();
                self.record_slot_error(idx, "AUTH_ERROR", &msg);
                self.emit_log(&format!("[{lbl}] Auth error: {msg} — update cookie."));
                let slot_ref = &self.slots[idx];
                self.emit_history_for_slot(slot_ref, "FATAL_ERROR", "AUTH_ERROR", &msg);
                if self.config.discord_alerts.notify_on_fatal_error {
                    self.notify_webhook(&format!("Cookie Expired: {lbl}"), &msg, 0xEF4444);
                }
                return false;
            }
            Err(RobloxApiError::RateLimited(msg)) => {
                self.slots[idx].last_relaunch_at = Some(now);
                self.slots[idx].extra_cooldown_until = Some(now + 60.0);
                self.last_any_launch_at = Some(now + 30.0);
                self.slots[idx].status = "RATE_LIMITED".to_string();
                self.slots[idx].last_event = msg.clone();
                self.record_slot_error(idx, "RATE_LIMITED", &msg);
                self.emit_log(&format!("[{lbl}] {msg} (waiting 60s)"));
                return false;
            }
            Err(RobloxApiError::Transient(msg)) => {
                self.slots[idx].last_relaunch_at = Some(now);
                self.slots[idx].status = "COOLDOWN".to_string();
                self.slots[idx].last_event = format!("Ticket error: {msg}");
                self.emit_log(&format!("[{lbl}] Launch aborted: {msg}"));
                return false;
            }
        };

        let (uri, btid) = match build_player_protocol_uri(
            &place_id,
            &ticket,
            &ps_url,
            None,
            &resolved_code,
            &job_id,
            None,
        ) {
            Ok(pair) => pair,
            Err(msg) => {
                self.slots[idx].last_relaunch_at = Some(now);
                self.slots[idx].status = "COOLDOWN".to_string();
                self.slots[idx].last_event = msg;
                return false;
            }
        };

        if force_kill {
            if let Some(target_pid) = self.slots[idx].pid {
                let kill_res = self.hooks.kill_pid(target_pid);
                if self.post_kill_delay_sec > 0.0 {
                    let mut waited = 0.0;
                    while waited < 3.0 {
                        self.hooks.sleep(0.25);
                        waited += 0.25;
                        if !self.hooks.get_pids().contains(&target_pid) {
                            break;
                        }
                    }
                }
                let still_alive = if kill_res.is_err() || self.post_kill_delay_sec > 0.0 {
                    self.hooks.get_pids().contains(&target_pid)
                } else {
                    false
                };
                if (kill_res.is_err() || self.post_kill_delay_sec > 0.0) && still_alive {
                    let err_msg = kill_res
                        .err()
                        .unwrap_or_else(|| "Access Denied: Roblox runs as Admin".to_string());
                    self.slots[idx].status = "NEED_ADMIN".to_string();
                    self.slots[idx].last_event = err_msg.clone();
                    self.record_slot_error(idx, "NEED_ADMIN", &err_msg);
                    if !self.slots[idx].admin_warned {
                        self.emit_log(&format!(
                            "[{lbl}] Access denied closing PID {target_pid}. Click 'Run as Admin'."
                        ));
                        self.slots[idx].admin_warned = true;
                    }
                    return false;
                }
            }
            let log_metas_for_sweep = list_roblox_player_logs(&self.log_dir, 40);
            self.sweep_duplicate_pids_for_slot(idx, None, &log_metas_for_sweep);
        }

        if let Some(lp) = self.slots[idx].log_path.take() {
            let resolved = std::fs::canonicalize(&lp).unwrap_or(lp);
            self.slots[idx].retired_logs.insert(resolved);
        }

        let redacted = redact_launch_uri(&uri);
        self.emit_log(&format!(
            "[{lbl}] Rejoining PlaceId {place_id} ({reason}) -> {redacted}"
        ));

        let _ = self.hooks.clear_cookies();

        let spawned_pid = match self.hooks.launch_protocol(&uri) {
            Ok(p) => p,
            Err(e) => {
                self.slots[idx].last_relaunch_at = Some(now);
                self.slots[idx].status = "NOT_RUNNING".to_string();
                self.slots[idx].last_event = format!("Launch failed: {e}");
                self.emit_log(&format!("[{lbl}] Launch failed: {e}"));
                return false;
            }
        };

        let wall_now = self.hooks.wall_clock();
        let was_manual = reason == "Manual launch" || reason == "Manual Rejoin All";
        {
            let slot = &mut self.slots[idx];
            slot.pid = spawned_pid;
            slot.launch_btid = btid;
            slot.launched_wall = wall_now;
            slot.profile.last_used_at = wall_now;
            slot.last_relaunch_at = Some(now);
            self.last_any_launch_at = Some(now);
            slot.rejoin_count += 1;
            slot.launch_attempts += 1;
            slot.counted_join_for_launch = false;
            slot.in_game_since = None;
            if bypass_cooldown {
                slot.consecutive_failures = 0;
            } else {
                slot.consecutive_failures += 1;
            }
            slot.admin_warned = false;
            slot.tray_since = None;
            slot.hung_since = None;
            slot.error_dialog_since = None;
            slot.pending_relaunch_reason = None;
            slot.auth_failed = false;
            slot.status = "LAUNCHING".to_string();
            slot.last_event = format!("Relaunched: {reason}");
            slot.last_redacted_uri = redacted;
            slot.parser.reset(now, "JOINING");
        }
        let ev_kind = if was_manual { "LAUNCH" } else { "REJOIN" };
        self.emit_history_for_slot(&self.slots[idx], ev_kind, "LAUNCHING", reason);

        if self.config.discord_alerts.notify_on_rejoin {
            self.notify_webhook(
                &format!("Rejoin: {lbl}"),
                &format!("PlaceId: `{place_id}`\nReason: {reason}"),
                0xF59E0B,
            );
        }
        let rej_cnt = self.slots[idx].rejoin_count;
        if self.config.discord_alerts.notify_on_rejoin_threshold
            && rej_cnt > self.config.discord_alerts.rejoin_threshold_count
            && !self.slots[idx].threshold_alerted
        {
            self.slots[idx].threshold_alerted = true;
            self.notify_webhook(
                &format!("Frequent Rejoin Alert: {lbl}"),
                &format!(
                    "Account `{lbl}` exceeded {} rejoins (current: {rej_cnt}).\nLast reason: {reason}",
                    self.config.discord_alerts.rejoin_threshold_count
                ),
                0xF97316,
            );
        }
        self.persist_profiles();
        true
    }

    fn compute_overall_status(&self) -> String {
        let enabled: Vec<&AccountSlot> = self.slots.iter().filter(|s| s.profile.enabled).collect();
        if enabled.is_empty() {
            return if self.slots.is_empty() {
                "NO_ACCOUNTS".to_string()
            } else {
                "STOPPED".to_string()
            };
        }
        let statuses: HashSet<&str> = enabled.iter().map(|s| s.status.as_str()).collect();
        if statuses.contains("NEED_ADMIN") {
            return "NEED_ADMIN".to_string();
        }
        if statuses.contains("AUTH_ERROR") {
            return "AUTH_ERROR".to_string();
        }
        if statuses.contains("OFFLINE") && statuses.len() == 1 {
            return "OFFLINE".to_string();
        }
        if enabled.iter().all(|s| s.status == "IN_GAME") {
            return "IN_GAME".to_string();
        }
        if enabled.iter().any(|s| {
            matches!(
                s.status.as_str(),
                "IN_GAME" | "LAUNCHING" | "JOINING" | "TELEPORTING" | "QUEUED" | "COOLDOWN"
            )
        }) {
            return "PARTIAL".to_string();
        }
        enabled
            .first()
            .map(|s| s.status.clone())
            .unwrap_or_else(|| "STOPPED".to_string())
    }

    fn slot_countdowns(&self, slot: &AccountSlot, effective_status: &str, now: f64) -> (Option<u64>, Option<u64>) {
        let next_restart = if slot.profile.periodic_restart_min > 0 && effective_status == "IN_GAME" {
            slot.in_game_since.map(|since| {
                let target = (slot.profile.periodic_restart_min as f64) * 60.0;
                (target - (now - since)).max(0.0).ceil() as u64
            })
        } else {
            None
        };

        if !self.running || self.paused_all || !slot.profile.enabled || slot.fatal_paused {
            return (None, next_restart);
        }

        let (disc_grace, tp_grace, _cd, join_timeout) = self.slot_timing(slot);
        let tray_grace = self.config.tray_grace_sec as f64;
        let freeze_grace = self.config.freeze_grace_sec as f64;
        let info = &slot.parser.info;
        let elapsed = (now - info.state_since).max(0.0);

        let next_rejoin = match effective_status {
            "COOLDOWN" | "RATE_LIMITED" => {
                let rem = self.cooldown_remaining(slot, now);
                if rem > 0.0 {
                    Some(rem.ceil() as u64)
                } else {
                    None
                }
            }
            "QUEUED" => {
                let rem = self.stagger_remaining(now);
                if rem > 0.0 {
                    Some(rem.ceil() as u64)
                } else {
                    Some(self.config.check_interval_sec.max(1))
                }
            }
            "DISCONNECTED" => {
                let eff_grace = info
                    .fast_rejoin_grace_sec
                    .map(|g| disc_grace.min(g))
                    .unwrap_or_else(|| {
                        if info.same_account_conflict {
                            disc_grace.min(3.0)
                        } else {
                            disc_grace
                        }
                    });
                let grace_rem = (eff_grace - elapsed).max(0.0);
                let cd_rem = self.cooldown_remaining(slot, now);
                Some(grace_rem.max(cd_rem).ceil() as u64)
            }
            "TELEPORTING" => Some((tp_grace - elapsed).max(0.0).ceil() as u64),
            "TRAY_ONLY" => {
                let t_el = slot.tray_since.map(|t| (now - t).max(0.0)).unwrap_or(0.0);
                Some((tray_grace - t_el).max(0.0).ceil() as u64)
            }
            "FROZEN" => {
                let h_el = slot.hung_since.map(|t| (now - t).max(0.0)).unwrap_or(0.0);
                Some((freeze_grace - h_el).max(0.0).ceil() as u64)
            }
            "ERROR_DIALOG" => {
                let d_el = slot.error_dialog_since.map(|t| (now - t).max(0.0)).unwrap_or(0.0);
                let d_grace = disc_grace.min(3.0);
                Some((d_grace - d_el).max(0.0).ceil() as u64)
            }
            "HOME_APP" => Some((disc_grace - elapsed).max(0.0).ceil() as u64),
            "JOINING" | "UNKNOWN" if slot.pid.is_some() => {
                Some((join_timeout - elapsed).max(0.0).ceil() as u64)
            }
            _ => None,
        };

        (next_rejoin, next_restart)
    }

    pub fn build_snapshot(&self, override_stopped: bool) -> MultiWatchdogSnapshot {
        let now = self.hooks.clock_mono();
        let vis_set: HashSet<u32> = self.last_visible_pids.iter().copied().collect();
        let (lock_st, lock_detail) = self.multi_guard.status();
        let mut acc_snaps = Vec::with_capacity(self.slots.len());
        let mut total_roblox_ram_mb = 0u64;
        let mut latest_err_wall = -1.0f64;
        let mut latest_error_account_id = String::new();
        let mut latest_error_account_label = String::new();
        let mut latest_error_status = String::new();
        let mut latest_error_message = String::new();
        let mut latest_error_at = String::new();

        for slot in &self.slots {
            let (target_pid, _, _) = self.slot_target(slot);
            let detected_place = if !slot.parser.info.place_id.is_empty() {
                slot.parser.info.place_id.clone()
            } else {
                target_pid
            };
            let st = if !slot.profile.enabled {
                if slot.fatal_paused {
                    slot.status.clone()
                } else {
                    "DISABLED".to_string()
                }
            } else if override_stopped && !self.running {
                "STOPPED".to_string()
            } else {
                slot.status.clone()
            };
            let game_name = self.resolve_game_name(&detected_place, &slot.profile.game_preset_id);
            total_roblox_ram_mb = total_roblox_ram_mb.saturating_add(slot.ram_mb);
            let rate = compute_join_success_rate(slot.launch_attempts, slot.join_success_count);
            let health = compute_health_score(
                &st,
                slot.fatal_paused,
                slot.disconnect_count,
                slot.launch_attempts,
                slot.join_success_count,
                slot.consecutive_failures,
                slot.ram_mb,
            );
            let (next_rejoin_in_sec, next_restart_in_sec) = self.slot_countdowns(slot, &st, now);

            if !slot.last_error_message.is_empty() && slot.last_error_wall >= latest_err_wall {
                latest_err_wall = slot.last_error_wall;
                latest_error_account_id = slot.profile.account_id.clone();
                latest_error_account_label = slot.profile.label();
                latest_error_status = slot.last_error_status.clone();
                latest_error_message = slot.last_error_message.clone();
                latest_error_at = slot.last_error_at.clone();
            }

            acc_snaps.push(AccountSnapshot {
                account_id: slot.profile.account_id.clone(),
                label: slot.profile.label(),
                username: slot.profile.username.clone(),
                display_name: slot.profile.display_name.clone(),
                user_id: slot.profile.user_id.clone(),
                enabled: slot.profile.enabled,
                status: st,
                pid: slot.pid,
                window_visible: slot.pid.map(|p| vis_set.contains(&p)).unwrap_or(false),
                log_file: slot
                    .log_path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
                place_id: detected_place,
                game_name,
                rejoin_count: slot.rejoin_count,
                last_event: slot.last_event.clone(),
                launch_uri: slot.last_redacted_uri.clone(),
                last_used_at: slot.profile.last_used_at,
                group_tag: slot.profile.group_tag.clone(),
                game_preset_id: slot.profile.game_preset_id.clone(),
                join_mode: slot.profile.join_mode.clone(),
                periodic_restart_min: slot.profile.periodic_restart_min,
                max_retries: slot.profile.max_retries,
                window_slot: slot.profile.window_slot,
                window_rect: slot.profile.window_rect.clone(),
                ram_mb: slot.ram_mb,
                disconnect_count: slot.disconnect_count,
                launch_attempts: slot.launch_attempts,
                join_success_count: slot.join_success_count,
                join_success_rate_pct: rate,
                health_score: health,
                consecutive_failures: slot.consecutive_failures,
                fatal_paused: slot.fatal_paused,
                next_rejoin_in_sec,
                next_restart_in_sec,
                last_error_message: slot.last_error_message.clone(),
                last_error_status: slot.last_error_status.clone(),
                last_error_at: slot.last_error_at.clone(),
            });
        }
        MultiWatchdogSnapshot {
            running: self.running,
            paused_all: self.paused_all,
            overall_status: if override_stopped && !self.running {
                "STOPPED".to_string()
            } else {
                self.compute_overall_status()
            },
            is_admin: is_admin(),
            multi_lock_status: lock_st,
            multi_lock_detail: lock_detail,
            player_exe: self.hooks.player_exe(),
            all_pids: self.last_pids.clone(),
            visible_pids: self.last_visible_pids.clone(),
            total_roblox_ram_mb,
            system_resources: self.hooks.system_resources(),
            latest_error_account_id,
            latest_error_account_label,
            latest_error_status,
            latest_error_message,
            latest_error_at,
            accounts: acc_snaps,
        }
    }

    pub fn inspect_snapshot(&mut self) -> MultiWatchdogSnapshot {
        let now = self.hooks.clock_mono();
        let live_pids = self.hooks.get_pids();
        let vis_pids = self.hooks.get_visible_pids(&live_pids);
        let error_dialogs = self.hooks.get_error_dialogs(&live_pids);
        let vis_set: HashSet<u32> = vis_pids.iter().copied().collect();
        self.last_pids = live_pids.clone();
        self.last_visible_pids = vis_pids;

        let log_metas = list_roblox_player_logs(&self.log_dir, 40);
        self.reconcile_bindings(&live_pids, &log_metas, now);
        let ram_map = self.hooks.get_ram_by_pid(&live_pids);
        for slot in &mut self.slots {
            slot.ram_mb = slot
                .pid
                .and_then(|p| ram_map.get(&p).copied())
                .unwrap_or(0);
        }

        if self.config.potato_textures {
            let exe = self.hooks.player_exe();
            if !exe.is_empty() && exe != self.last_potato_exe_checked {
                self.last_potato_exe_checked = exe;
                if let Ok(moved) = self.hooks.ensure_potato_textures() {
                    if moved > 0 {
                        self.emit_log(&format!(
                            "Potato Textures: auto-applied to new Roblox version ({moved} entries)."
                        ));
                    }
                }
            }
        }

        let live_pid_set: HashSet<u32> = live_pids.iter().copied().collect();
        self.eco_applied_pids.retain(|p| live_pid_set.contains(p));
        let eco_mode = self.config.eco_cpu_mode.clone();
        if eco_mode != self.last_eco_mode {
            self.eco_applied_pids.clear();
            self.last_eco_mode = eco_mode.clone();
        }
        if eco_mode != "off" && !live_pids.is_empty() {
            let pending: Vec<u32> = live_pids
                .iter()
                .copied()
                .filter(|p| !self.eco_applied_pids.contains(p))
                .collect();
            if !pending.is_empty() {
                let updated = self.hooks.apply_eco_cpu(&pending, &eco_mode);
                for p in pending {
                    self.eco_applied_pids.insert(p);
                }
                if updated > 0 {
                    self.emit_log(&format!(
                        "Applied CPU mode '{eco_mode}' to {updated} Roblox process(es)."
                    ));
                }
            }
        }

        if self.config.ram_trim_enabled && !live_pids.is_empty() {
            let interval = (self.config.ram_trim_interval_sec as f64).max(15.0);
            match self.last_ram_trim_at {
                None => {
                    self.last_ram_trim_at = Some(now);
                }
                Some(prev) if (now - prev) >= interval => {
                    self.last_ram_trim_at = Some(now);
                    let rep = self.hooks.trim_memory(&live_pids);
                    if rep.freed_mb > 0 {
                        self.emit_log(&format!(
                            "RAM Trimmer: freed {} MB across {} process(es) ({} MB -> {} MB).",
                            rep.freed_mb, rep.trimmed_count, rep.before_mb, rep.after_mb
                        ));
                    }
                }
                _ => {}
            }
        }

        for slot in &mut self.slots {
            if !slot.profile.enabled {
                if !slot.fatal_paused {
                    slot.status = "DISABLED".to_string();
                }
                continue;
            }
            if let Some(lp) = slot.log_path.clone() {
                slot.parser.poll_file(Some(&lp), now);
            }
            let info = &slot.parser.info;
            if !self.running {
                if let Some(pid) = slot.pid {
                    if let Some(msg) = error_dialogs.get(&pid) {
                        slot.status = "ERROR_DIALOG".to_string();
                        slot.last_event = format!("Error popup: {}", summarize_dialog_text(msg));
                    } else if slot.log_path.is_some() {
                        slot.status = info.state.clone();
                        slot.last_event = info.last_event_text.clone();
                    } else {
                        slot.status = if vis_set.contains(&pid) {
                            "JOINING".to_string()
                        } else {
                            "TRAY_ONLY".to_string()
                        };
                        slot.last_event = format!("Running PID {pid}");
                    }
                } else {
                    slot.status = "STOPPED".to_string();
                }
            } else if slot.pid.is_none() {
                slot.status = "NOT_RUNNING".to_string();
            } else if let Some(pid) = slot.pid {
                if let Some(msg) = error_dialogs.get(&pid) {
                    slot.status = "ERROR_DIALOG".to_string();
                    slot.last_event = format!("Error popup: {}", summarize_dialog_text(msg));
                } else if !vis_set.contains(&pid) {
                    slot.status = "TRAY_ONLY".to_string();
                } else if slot.log_path.is_some() {
                    slot.status = info.state.clone();
                }
            }
        }
        self.build_snapshot(!self.running)
    }

    pub fn step(&mut self) -> MultiWatchdogSnapshot {
        let now = self.hooks.clock_mono();
        let live_pids = self.hooks.get_pids();
        let vis_pids = self.hooks.get_visible_pids(&live_pids);
        let error_dialogs = self.hooks.get_error_dialogs(&live_pids);
        for (cpid, cmsg) in self.hooks.dismiss_crash_dialogs() {
            self.emit_log(&format!(
                "Dismissed RobloxCrashHandler popup (PID {cpid}): {}",
                summarize_dialog_text(&cmsg)
            ));
        }
        let vis_set: HashSet<u32> = vis_pids.iter().copied().collect();
        self.last_pids = live_pids.clone();
        self.last_visible_pids = vis_pids;

        let log_metas = list_roblox_player_logs(&self.log_dir, 40);
        self.reconcile_bindings(&live_pids, &log_metas, now);
        let ram_map = self.hooks.get_ram_by_pid(&live_pids);
        for slot in &mut self.slots {
            slot.ram_mb = slot
                .pid
                .and_then(|p| ram_map.get(&p).copied())
                .unwrap_or(0);
        }

        if self.config.potato_textures {
            let exe = self.hooks.player_exe();
            if !exe.is_empty() && exe != self.last_potato_exe_checked {
                self.last_potato_exe_checked = exe;
                if let Ok(moved) = self.hooks.ensure_potato_textures() {
                    if moved > 0 {
                        self.emit_log(&format!(
                            "Potato Textures: auto-applied to new Roblox version ({moved} entries)."
                        ));
                    }
                }
            }
        }

        let tray_grace = self.config.tray_grace_sec as f64;
        let load_timeout = self.config.load_timeout_sec as f64;
        let mut any_newly_in_game = false;

        let count = self.slots.len();
        for idx in 0..count {
            let (disc_grace, tp_grace, _cd, join_timeout) = self.slot_timing(&self.slots[idx]);
            if self.slots[idx].fatal_paused {
                continue;
            }
            if !self.slots[idx].profile.enabled {
                self.slots[idx].status = "DISABLED".to_string();
                self.slots[idx].last_event = "Disabled by user".to_string();
                self.slots[idx].in_game_since = None;
                self.slots[idx].hung_since = None;
                self.slots[idx].error_dialog_since = None;
                self.slots[idx].pending_relaunch_reason = None;
                continue;
            }
            if self.slots[idx].auth_failed {
                self.slots[idx].status = "AUTH_ERROR".to_string();
                self.slots[idx].in_game_since = None;
                self.slots[idx].hung_since = None;
                continue;
            }

            if self.paused_all {
                if let Some(lp) = self.slots[idx].log_path.clone() {
                    self.slots[idx].parser.poll_file(Some(&lp), now);
                }
                if self.slots[idx].pid.is_some()
                    && self.slots[idx].parser.info.state == "IN_GAME"
                {
                    self.slots[idx].status = "IN_GAME".to_string();
                    self.slots[idx].last_event = "In Game (Paused All)".to_string();
                } else {
                    self.slots[idx].status = "PAUSED_ALL".to_string();
                    self.slots[idx].last_event = "Paused All — auto-rejoin suspended".to_string();
                }
                continue;
            }

            let Some(pid) = self.slots[idx].pid else {
                self.slots[idx].tray_since = None;
                self.slots[idx].hung_since = None;
                self.slots[idx].error_dialog_since = None;
                let was_active = matches!(
                    self.slots[idx].status.as_str(),
                    "IN_GAME" | "TELEPORTING" | "JOINING"
                );
                if was_active {
                    self.slots[idx].disconnect_count += 1;
                    self.record_slot_error(idx, "NOT_RUNNING", "Roblox closed / crashed");
                    self.emit_history_for_slot(
                        &self.slots[idx],
                        "DISCONNECT",
                        "NOT_RUNNING",
                        "Roblox closed / crashed",
                    );
                }
                self.slots[idx].in_game_since = None;
                self.slots[idx].admin_warned = false;
                if !self.slots[idx].launch_btid.is_empty() {
                    if let Some(last) = self.slots[idx].last_relaunch_at {
                        if (now - last) < 12.0 {
                            self.slots[idx].status = "LAUNCHING".to_string();
                            self.slots[idx].last_event = "Waiting for Roblox process...".to_string();
                            continue;
                        }
                    }
                }
                self.slots[idx].status = "NOT_RUNNING".to_string();
                let reason = self.slots[idx]
                    .pending_relaunch_reason
                    .clone()
                    .unwrap_or_else(|| "Roblox closed / crashed".to_string());
                self.trigger_slot_relaunch(
                    idx,
                    &reason,
                    now,
                    false,
                    false,
                    false,
                    "",
                    "",
                );
                continue;
            };

            self.sweep_duplicate_pids_for_slot(idx, Some(pid), &log_metas);

            if let Some(dialog_msg) = error_dialogs.get(&pid) {
                self.slots[idx].tray_since = None;
                self.slots[idx].hung_since = None;
                self.slots[idx].in_game_since = None;
                if self.slots[idx].error_dialog_since.is_none() {
                    self.slots[idx].error_dialog_since = Some(now);
                }
                let dialog_grace = disc_grace.min(3.0);
                let dialog_elapsed =
                    (now - self.slots[idx].error_dialog_since.unwrap_or(now)).max(0.0);
                let summary = summarize_dialog_text(dialog_msg);
                if self.slots[idx].status != "ERROR_DIALOG" {
                    self.slots[idx].disconnect_count += 1;
                    let emsg = format!("Error popup: {summary}");
                    self.record_slot_error(idx, "ERROR_DIALOG", &emsg);
                    self.emit_history_for_slot(&self.slots[idx], "DISCONNECT", "ERROR_DIALOG", &emsg);
                }
                self.slots[idx].status = "ERROR_DIALOG".to_string();
                self.slots[idx].last_event = format!(
                    "Error popup: {summary} ({}s/{}s)",
                    dialog_elapsed as u64, dialog_grace as u64
                );
                if dialog_elapsed >= dialog_grace {
                    let reason = format!("Error popup: {summary}");
                    let launched = self.trigger_slot_relaunch(
                        idx,
                        &reason,
                        now,
                        true,
                        false,
                        false,
                        "",
                        "",
                    );
                    if !launched
                        && self.slots[idx].pid == Some(pid)
                        && self.slots[idx].status != "NEED_ADMIN"
                        && self.slots[idx].profile.enabled
                    {
                        match self.hooks.kill_pid(pid) {
                            Ok(()) => {
                                if let Some(lp) = self.slots[idx].log_path.take() {
                                    let resolved = std::fs::canonicalize(&lp).unwrap_or(lp);
                                    self.slots[idx].retired_logs.insert(resolved);
                                }
                                self.slots[idx].pid = None;
                                self.slots[idx].error_dialog_since = None;
                                self.slots[idx].launch_btid.clear();
                                self.slots[idx].launched_wall = 0.0;
                                self.slots[idx].pending_relaunch_reason = Some(reason);
                                let lbl = self.slots[idx].profile.label();
                                self.emit_log(&format!(
                                    "[{lbl}] Dismissed stuck Roblox error popup (PID {pid}): {summary}"
                                ));
                            }
                            Err(err_msg) => {
                                self.slots[idx].status = "NEED_ADMIN".to_string();
                                self.slots[idx].last_event = err_msg;
                            }
                        }
                    }
                }
                continue;
            }
            self.slots[idx].error_dialog_since = None;

            if !vis_set.contains(&pid) {
                self.slots[idx].in_game_since = None;
                self.slots[idx].hung_since = None;
                if self.slots[idx].tray_since.is_none() {
                    self.slots[idx].tray_since = Some(now);
                }
                let tray_elapsed = (now - self.slots[idx].tray_since.unwrap_or(now)).max(0.0);
                self.slots[idx].status = "TRAY_ONLY".to_string();
                self.slots[idx].last_event =
                    format!("Roblox in Tray only ({}s/{}s)", tray_elapsed as u64, tray_grace as u64);
                if tray_elapsed >= tray_grace {
                    self.trigger_slot_relaunch(
                        idx,
                        "Roblox in Tray only (no game window)",
                        now,
                        true,
                        false,
                        false,
                        "",
                        "",
                    );
                }
                continue;
            }

            self.slots[idx].tray_since = None;
            let freeze_grace = self.config.freeze_grace_sec as f64;
            if freeze_grace > 0.0 && self.hooks.is_pid_hung(pid) {
                if self.slots[idx].hung_since.is_none() {
                    self.slots[idx].hung_since = Some(now);
                }
                let hung_elapsed = (now - self.slots[idx].hung_since.unwrap_or(now)).max(0.0);
                if self.slots[idx].status != "FROZEN" {
                    self.slots[idx].disconnect_count += 1;
                    self.record_slot_error(idx, "FROZEN", "Window Not Responding");
                    self.emit_history_for_slot(
                        &self.slots[idx],
                        "DISCONNECT",
                        "FROZEN",
                        "Window Not Responding",
                    );
                }
                self.slots[idx].status = "FROZEN".to_string();
                self.slots[idx].last_event = format!(
                    "Window Not Responding ({}s/{}s)",
                    hung_elapsed as u64, freeze_grace as u64
                );
                if hung_elapsed >= freeze_grace {
                    self.trigger_slot_relaunch(
                        idx,
                        "Window frozen / Not Responding",
                        now,
                        true,
                        false,
                        false,
                        "",
                        "",
                    );
                }
                continue;
            }
            self.slots[idx].hung_since = None;

            let prev_state = self.slots[idx].status.clone();
            let lp_opt = self.slots[idx].log_path.clone();
            if let Some(ref lp) = lp_opt {
                self.slots[idx].parser.poll_file(Some(lp), now);
            }
            let info = self.slots[idx].parser.info.clone();
            let elapsed = (now - info.state_since).max(0.0);

            match info.state.as_str() {
                "IN_GAME" => {
                    let (stall_reason, load_event) = evaluate_loading_stall(
                        &info,
                        now,
                        load_timeout,
                        self.config.load_stall_grace_sec as f64,
                        DEFAULT_UNIVERSE_ID,
                    );
                    if let Some(reason) = stall_reason {
                        self.slots[idx].in_game_since = None;
                        self.slots[idx].was_game_loaded = false;
                        self.trigger_slot_relaunch(idx, &reason, now, true, false, false, "", "");
                    } else {
                        self.slots[idx].offline_logged = false;
                        self.slots[idx].pending_relaunch_reason = None;
                        self.slots[idx].error_dialog_since = None;
                        if info.game_loaded
                            || (info.universe_id != DEFAULT_UNIVERSE_ID
                                && info.load_stall_warning.is_empty())
                        {
                            self.slots[idx].consecutive_failures = 0;
                        }
                        if self.slots[idx].in_game_since.is_none() {
                            self.slots[idx].in_game_since = Some(now);
                        }
                        self.slots[idx].status = "IN_GAME".to_string();
                        self.slots[idx].last_event =
                            load_event.unwrap_or_else(|| info.last_event_text.clone());
                        if prev_state != "IN_GAME"
                            || (info.game_loaded && !self.slots[idx].was_game_loaded)
                        {
                            any_newly_in_game = true;
                        }
                        if !self.slots[idx].counted_join_for_launch {
                            self.slots[idx].counted_join_for_launch = true;
                            self.slots[idx].join_success_count += 1;
                            self.slots[idx].threshold_alerted = false;
                            let lbl = self.slots[idx].profile.label();
                            let (pid_t, _, _) = self.slot_target(&self.slots[idx]);
                            let gname = self.resolve_game_name(&pid_t, &self.slots[idx].profile.game_preset_id);
                            self.emit_history_for_slot(
                                &self.slots[idx],
                                "JOIN_SUCCESS",
                                "IN_GAME",
                                &format!("Joined {gname}"),
                            );
                            if self.config.discord_alerts.notify_on_join_success {
                                self.notify_webhook(
                                    &format!("Joined Game: {lbl}"),
                                    &format!("Game: {gname} (`{pid_t}`)\nStatus: IN_GAME"),
                                    0x22C55E,
                                );
                            }
                        }
                        self.slots[idx].was_game_loaded = info.game_loaded;
                        let pr_min = self.slots[idx].profile.periodic_restart_min;
                        if pr_min > 0 {
                            let in_game_elapsed =
                                (now - self.slots[idx].in_game_since.unwrap_or(now)).max(0.0);
                            if in_game_elapsed >= (pr_min as f64) * 60.0 {
                                let msg = format!("Scheduled restart ({pr_min}m)");
                                self.trigger_slot_relaunch(
                                    idx, &msg, now, true, false, false, "", "",
                                );
                            }
                        }
                    }
                }
                "TELEPORTING" => {
                    self.slots[idx].in_game_since = None;
                    self.slots[idx].status = "TELEPORTING".to_string();
                    self.slots[idx].last_event = format!(
                        "{} ({}s/{}s)",
                        info.last_event_text, elapsed as u64, tp_grace as u64
                    );
                    if elapsed >= tp_grace {
                        self.trigger_slot_relaunch(
                            idx,
                            "Teleport timed out",
                            now,
                            true,
                            false,
                            false,
                            "",
                            "",
                        );
                    }
                }
                "DISCONNECTED" => {
                    self.slots[idx].in_game_since = None;
                    if let Some(ref fatal) = info.fatal_status {
                        self.slots[idx].profile.enabled = false;
                        self.slots[idx].fatal_paused = true;
                        self.slots[idx].status = fatal.clone();
                        self.slots[idx].last_event = info.last_event_text.clone();
                        self.record_slot_error(idx, fatal, &info.last_event_text);
                        let lbl = self.slots[idx].profile.label();
                        self.emit_log(&format!("[{lbl}] Fatal Roblox error ({fatal}): {}", info.last_event_text));
                        self.emit_history_for_slot(
                            &self.slots[idx],
                            "FATAL_ERROR",
                            fatal,
                            &info.last_event_text,
                        );
                        if self.config.discord_alerts.notify_on_fatal_error {
                            self.notify_webhook(&format!("{fatal}: {lbl}"), &info.last_event_text, 0xEF4444);
                        }
                        self.persist_profiles();
                        continue;
                    }
                    if prev_state != "DISCONNECTED" {
                        self.slots[idx].disconnect_count += 1;
                        self.record_slot_error(idx, "DISCONNECTED", &info.last_event_text);
                        self.emit_history_for_slot(
                            &self.slots[idx],
                            "DISCONNECT",
                            "DISCONNECTED",
                            &info.last_event_text,
                        );
                    }
                    self.slots[idx].status = "DISCONNECTED".to_string();
                    let effective_grace = info
                        .fast_rejoin_grace_sec
                        .map(|g| disc_grace.min(g))
                        .unwrap_or_else(|| {
                            if info.same_account_conflict {
                                disc_grace.min(3.0)
                            } else {
                                disc_grace
                            }
                        });
                    self.slots[idx].last_event = format!(
                        "{} ({}s/{}s)",
                        info.last_event_text, elapsed as u64, effective_grace as u64
                    );
                    if elapsed >= effective_grace {
                        let why = if info.same_account_conflict {
                            "Same account conflict (264/273/276) — relaunching with isolated AuthTicket"
                                .to_string()
                        } else if !info.last_reason.is_empty() {
                            format!("Disconnected ({})", info.last_reason)
                        } else {
                            "Disconnected".to_string()
                        };
                        let extra_cd = info.backoff_cooldown_sec;
                        let launched = self.trigger_slot_relaunch(
                            idx, &why, now, true, false, false, "", "",
                        );
                        if launched {
                            if let Some(min_cd) = extra_cd {
                                self.slots[idx].extra_cooldown_until = Some(now + (min_cd as f64));
                            }
                        }
                    }
                }
                "HOME_APP" => {
                    self.slots[idx].in_game_since = None;
                    self.slots[idx].status = "HOME_APP".to_string();
                    self.slots[idx].last_event = format!(
                        "On Roblox Home App ({}s/{}s)",
                        elapsed as u64, disc_grace as u64
                    );
                    if elapsed >= disc_grace {
                        self.trigger_slot_relaunch(
                            idx,
                            "Stuck on Roblox Home App",
                            now,
                            true,
                            false,
                            false,
                            "",
                            "",
                        );
                    }
                }
                _ => {
                    self.slots[idx].in_game_since = None;
                    self.slots[idx].status = info.state.clone();
                    self.slots[idx].last_event = format!(
                        "Waiting for connection ({}s/{}s)",
                        elapsed as u64, join_timeout as u64
                    );
                    if elapsed >= join_timeout {
                        self.trigger_slot_relaunch(
                            idx,
                            "Join/Load timed out",
                            now,
                            true,
                            false,
                            false,
                            "",
                            "",
                        );
                    }
                }
            }
        }

        let wall_now = self.hooks.wall_clock();
        let settled_pids: Vec<u32> = live_pids
            .iter()
            .copied()
            .filter(|&p| self.is_pid_settled(p, wall_now))
            .collect();
        let settled_set: HashSet<u32> = settled_pids.iter().copied().collect();

        self.eco_applied_pids.retain(|p| settled_set.contains(p));
        let eco_mode = self.config.eco_cpu_mode.clone();
        if eco_mode != self.last_eco_mode {
            self.eco_applied_pids.clear();
            self.last_eco_mode = eco_mode.clone();
        }
        if eco_mode != "off" && !settled_pids.is_empty() {
            let pending: Vec<u32> = settled_pids
                .iter()
                .copied()
                .filter(|p| !self.eco_applied_pids.contains(p))
                .collect();
            if !pending.is_empty() {
                let updated = self.hooks.apply_eco_cpu(&pending, &eco_mode);
                for p in pending {
                    self.eco_applied_pids.insert(p);
                }
                if updated > 0 {
                    self.emit_log(&format!(
                        "Applied CPU mode '{eco_mode}' to {updated} Roblox process(es)."
                    ));
                }
            }
        }

        if self.config.ram_trim_enabled && !settled_pids.is_empty() {
            let interval = (self.config.ram_trim_interval_sec as f64).max(15.0);
            match self.last_ram_trim_at {
                None => {
                    self.last_ram_trim_at = Some(now);
                }
                Some(prev) if (now - prev) >= interval => {
                    self.last_ram_trim_at = Some(now);
                    let rep = self.hooks.trim_memory(&settled_pids);
                    if rep.freed_mb > 0 {
                        self.emit_log(&format!(
                            "RAM Trimmer: freed {} MB across {} process(es) ({} MB -> {} MB).",
                            rep.freed_mb, rep.trimmed_count, rep.before_mb, rep.after_mb
                        ));
                    }
                }
                _ => {}
            }
        }

        if any_newly_in_game && self.slots.len() > 1 {
            let _ = self.hooks.clear_cookies();
        }
        if any_newly_in_game && self.config.auto_tile_windows {
            let pids_to_tile: Vec<u32> = self
                .slots
                .iter()
                .filter_map(|s| s.pid.filter(|p| vis_set.contains(p)))
                .collect();
            let titles: HashMap<u32, String> = self
                .slots
                .iter()
                .filter_map(|s| s.pid.map(|p| (p, s.profile.label())))
                .collect();
            let pid_slots: HashMap<u32, usize> = self
                .slots
                .iter()
                .filter_map(|s| s.pid.zip(s.profile.window_slot))
                .collect();
            let pid_rects: HashMap<u32, AccountWindowRect> = self
                .slots
                .iter()
                .filter_map(|s| s.pid.and_then(|p| s.profile.window_rect.clone().map(|r| (p, r))))
                .collect();
            if !pids_to_tile.is_empty() {
                let _ = self.hooks.tile_windows_custom(
                    &pids_to_tile,
                    &titles,
                    &pid_slots,
                    &pid_rects,
                    self.config.window_monitor,
                    &self.config.window_layout_mode,
                    self.config.window_width,
                    self.config.window_height,
                    self.config.window_gap_px,
                );
            }
        }

        self.build_snapshot(false)
    }

    pub fn launch_account_now(
        &mut self,
        account_id: &str,
        place_id_override: &str,
        ps_override: &str,
        bypass_stagger: bool,
    ) -> Result<(), String> {
        let Some(idx) = self.slots.iter().position(|s| s.profile.account_id == account_id) else {
            return Err("Account not found".to_string());
        };
        if !self.slots[idx].profile.enabled {
            self.slots[idx].profile.enabled = true;
            self.persist_profiles();
        }
        let now = self.hooks.clock_mono();
        self.slots[idx].auth_failed = false;
        self.slots[idx].fatal_paused = false;
        self.slots[idx].extra_cooldown_until = None;
        let ok = self.trigger_slot_relaunch(
            idx,
            "Manual launch",
            now,
            true,
            true,
            bypass_stagger,
            place_id_override,
            ps_override,
        );
        if !ok {
            return Err(self.slots[idx].last_event.clone());
        }
        Ok(())
    }

    pub fn kill_account_now(&mut self, account_id: &str) -> Result<(), String> {
        let Some(idx) = self.slots.iter().position(|s| s.profile.account_id == account_id) else {
            return Err("Account not found".to_string());
        };
        self.slots[idx].profile.enabled = false;
        if let Some(pid) = self.slots[idx].pid.take() {
            if let Err(msg) = self.hooks.kill_pid(pid) {
                self.slots[idx].pid = Some(pid);
                self.slots[idx].status = "NEED_ADMIN".to_string();
                self.slots[idx].last_event = msg.clone();
                self.persist_profiles();
                return Err(msg);
            }
        }
        if let Some(lp) = self.slots[idx].log_path.take() {
            let resolved = std::fs::canonicalize(&lp).unwrap_or(lp);
            self.slots[idx].retired_logs.insert(resolved);
        }
        self.slots[idx].launch_btid.clear();
        self.slots[idx].launched_wall = 0.0;
        self.slots[idx].hung_since = None;
        self.slots[idx].error_dialog_since = None;
        self.slots[idx].pending_relaunch_reason = None;
        self.slots[idx].status = "DISABLED".to_string();
        self.slots[idx].last_event = "Stopped by user".to_string();
        let lbl = self.slots[idx].profile.label();
        self.emit_log(&format!("[{lbl}] Stopped and moved to Inactive lane."));
        self.persist_profiles();
        Ok(())
    }

    pub fn tile_windows_now(&mut self) -> usize {
        let live_pids = self.hooks.get_pids();
        let vis_pids = self.hooks.get_visible_pids(&live_pids);
        let vis_set: HashSet<u32> = vis_pids.iter().copied().collect();
        let log_metas = list_roblox_player_logs(&self.log_dir, 40);
        let now = self.hooks.clock_mono();
        self.reconcile_bindings(&live_pids, &log_metas, now);

        let mut pids: Vec<u32> = self
            .slots
            .iter()
            .filter_map(|s| s.pid.filter(|p| vis_set.contains(p)))
            .collect();
        if pids.is_empty() {
            pids = vis_pids;
        }
        let titles: HashMap<u32, String> = self
            .slots
            .iter()
            .filter_map(|s| s.pid.map(|p| (p, s.profile.label())))
            .collect();
        let pid_slots: HashMap<u32, usize> = self
            .slots
            .iter()
            .filter_map(|s| s.pid.zip(s.profile.window_slot))
            .collect();
        let pid_rects: HashMap<u32, AccountWindowRect> = self
            .slots
            .iter()
            .filter_map(|s| s.pid.and_then(|p| s.profile.window_rect.clone().map(|r| (p, r))))
            .collect();
        let count = self.hooks.tile_windows_custom(
            &pids,
            &titles,
            &pid_slots,
            &pid_rects,
            self.config.window_monitor,
            &self.config.window_layout_mode,
            self.config.window_width,
            self.config.window_height,
            self.config.window_gap_px,
        );
        self.emit_log(&format!("Arranged {count} Roblox windows."));
        count
    }
}

fn persist_log_line(app_log_dir: Option<&Path>, line: &str) {
    let Some(dir) = app_log_dir else {
        return;
    };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let filename = format!("rainblox-{}.log", Local::now().format("%Y-%m-%d"));
    let path = dir.join(filename);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn prune_old_app_logs(dir: &Path, keep_days: u64) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = Duration::from_secs(keep_days.max(1) * 86_400);
    let now = SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if !(name.starts_with("rainblox-") && name.ends_with(".log")) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if let Ok(modified) = meta.modified() {
                if let Ok(age) = now.duration_since(modified) {
                    if age > cutoff {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }
    }
}

pub struct WatchdogController {
    engine: Arc<Mutex<WatchdogEngine>>,
    latest_snapshot: Arc<Mutex<MultiWatchdogSnapshot>>,
    logs: Arc<Mutex<VecDeque<String>>>,
    stop_flag: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
    store: AccountStore,
    auth: RobloxAuthClient,
    app_log_dir: Option<PathBuf>,
}

impl WatchdogController {
    pub fn new(
        config: AppConfig,
        store: AccountStore,
        auth: RobloxAuthClient,
        multi_guard: Arc<MultiInstanceGuard>,
        app_log_dir: Option<PathBuf>,
    ) -> Self {
        if let Some(ref dir) = app_log_dir {
            let _ = fs::create_dir_all(dir);
            prune_old_app_logs(dir, 7);
        }
        let accounts = store.load();
        let hooks: Arc<dyn WatchdogHooks> = Arc::new(LiveWatchdogHooks::new(auth.clone()));
        let mut engine =
            WatchdogEngine::new(config.clone(), accounts, hooks, {
                let s = store.clone();
                Arc::new(move |prof| s.decrypt_cookie(prof))
            }, multi_guard.clone(), None, 1.0);

        let logs = Arc::new(Mutex::new(VecDeque::with_capacity(400)));
        let logs_sink = Arc::clone(&logs);
        let dir_sink = app_log_dir.clone();
        let sink: LogSink = Arc::new(move |msg: &str| {
            let ts = Local::now().format("%H:%M:%S");
            let formatted = format!("[{ts}] {msg}");
            persist_log_line(dir_sink.as_deref(), &formatted);
            let mut g = logs_sink.lock().expect("logs mutex");
            if g.len() >= 400 {
                g.pop_front();
            }
            g.push_back(formatted);
        });

        let store_cb = store.clone();
        let persist_cb: Arc<dyn Fn(&[AccountProfile]) + Send + Sync> =
            Arc::new(move |list: &[AccountProfile]| {
                let _ = store_cb.save(list);
            });
        engine.set_callbacks(Some(sink), Some(persist_cb));
        if let Some(dir_hist) = app_log_dir.clone() {
            engine.set_history_sink(Some(Arc::new(move |ev| {
                crate::telemetry::append_history_event(&dir_hist, &ev);
            })));
        }

        let initial_snap = engine.inspect_snapshot();
        Self {
            engine: Arc::new(Mutex::new(engine)),
            latest_snapshot: Arc::new(Mutex::new(initial_snap)),
            logs,
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
            store,
            auth,
            app_log_dir,
        }
    }

    pub fn log_dir_path(&self) -> Option<PathBuf> {
        self.app_log_dir.clone()
    }

    pub fn snapshot(&self) -> MultiWatchdogSnapshot {
        self.latest_snapshot
            .lock()
            .expect("snap mutex")
            .clone()
    }

    pub fn refresh_now(&self) -> MultiWatchdogSnapshot {
        let snap = {
            let mut eng = self.engine.lock().expect("engine mutex");
            if eng.is_running() {
                eng.step()
            } else {
                eng.inspect_snapshot()
            }
        };
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        snap
    }

    pub fn config(&self) -> AppConfig {
        self.engine.lock().expect("engine mutex").config.clone()
    }

    pub fn update_config(&self, cfg: AppConfig) {
        self.engine.lock().expect("engine mutex").update_config(cfg);
    }

    pub fn reload_accounts_from_store(&self) -> MultiWatchdogSnapshot {
        let list = self.store.load();
        let snap = {
            let mut eng = self.engine.lock().expect("engine mutex");
            eng.set_accounts(list);
            eng.inspect_snapshot()
        };
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        snap
    }

    pub fn logs(&self) -> Vec<String> {
        self.logs.lock().expect("logs mutex").iter().cloned().collect()
    }

    pub fn clear_logs(&self) {
        self.logs.lock().expect("logs mutex").clear();
    }

    pub fn append_log(&self, msg: &str) {
        let ts = Local::now().format("%H:%M:%S");
        let formatted = format!("[{ts}] {msg}");
        persist_log_line(self.app_log_dir.as_deref(), &formatted);
        let mut g = self.logs.lock().expect("logs mutex");
        if g.len() >= 400 {
            g.pop_front();
        }
        g.push_back(formatted);
    }

    pub fn start(&self) {
        let mut wg = self.worker.lock().expect("worker mutex");
        if wg.is_some() {
            return;
        }
        {
            let mut eng = self.engine.lock().expect("engine mutex");
            eng.set_running(true);
            eng.ensure_multi_guard();
            eng.emit_log("Watchdog started (multi-account).");
        }
        self.stop_flag.store(false, Ordering::SeqCst);

        let engine = Arc::clone(&self.engine);
        let snap_cache = Arc::clone(&self.latest_snapshot);
        let stop = Arc::clone(&self.stop_flag);
        let handle = thread::Builder::new()
            .name("RainbloxWatchdogLoop".to_string())
            .spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let interval = {
                        let mut eng = engine.lock().expect("engine mutex");
                        let snap = eng.step();
                        *snap_cache.lock().expect("snap mutex") = snap;
                        eng.config.check_interval_sec.clamp(1, 30)
                    };
                    let steps = interval * 4;
                    for _ in 0..steps {
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(250));
                    }
                }
            })
            .expect("spawn watchdog loop");
        *wg = Some(handle);
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let handle = self.worker.lock().expect("worker mutex").take();
        if let Some(h) = handle {
            let _ = h.join();
        }
        let snap = {
            let mut eng = self.engine.lock().expect("engine mutex");
            eng.set_running(false);
            eng.emit_log("Watchdog stopped by user.");
            eng.inspect_snapshot()
        };
        *self.latest_snapshot.lock().expect("snap mutex") = snap;
    }

    pub fn poll_idle_once(&self) {
        let is_running = self.engine.lock().expect("engine mutex").is_running();
        if !is_running {
            let _ = self.refresh_now();
        }
    }

    pub fn launch_account_now(
        &self,
        account_id: &str,
        place_override: &str,
        ps_override: &str,
    ) -> Result<MultiWatchdogSnapshot, String> {
        let mut eng = self.engine.lock().expect("engine mutex");
        eng.launch_account_now(account_id, place_override, ps_override, true)?;
        let snap = eng.build_snapshot(!eng.is_running());
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        Ok(snap)
    }

    pub fn launch_selected(
        &self,
        ids: &[String],
        place_override: &str,
        ps_override: &str,
    ) -> Result<usize, String> {
        let mut launched = 0usize;
        let mut list = self.store.load();
        for acc in &mut list {
            if ids.iter().any(|id| id == &acc.account_id) {
                acc.enabled = true;
            }
        }
        let _ = self.store.save(&list);
        {
            let mut eng = self.engine.lock().expect("engine mutex");
            eng.set_accounts(list);
            let stagger = eng.config.launch_stagger_sec;
            for (idx, id) in ids.iter().enumerate() {
                if eng.launch_account_now(id, place_override, ps_override, idx == 0).is_ok() {
                    launched += 1;
                    if idx + 1 < ids.len() && stagger > 0 {
                        thread::sleep(Duration::from_millis((stagger as u64).min(15) * 1000));
                    }
                }
            }
            let snap = eng.build_snapshot(!eng.is_running());
            *self.latest_snapshot.lock().expect("snap mutex") = snap;
        }
        Ok(launched)
    }

    pub fn rejoin_all_now(&self) -> usize {
        let mut eng = self.engine.lock().expect("engine mutex");
        let now = eng.hooks.clock_mono();
        let n = eng.slots.len();
        let mut count = 0usize;
        for i in 0..n {
            if eng.slots[i].profile.enabled
                && eng.trigger_slot_relaunch(i, "Manual Rejoin All", now, true, true, true, "", "")
            {
                count += 1;
            }
        }
        let snap = eng.build_snapshot(!eng.is_running());
        *self.latest_snapshot.lock().expect("snap mutex") = snap;
        count
    }

    pub fn kill_account_now(&self, account_id: &str) -> Result<MultiWatchdogSnapshot, String> {
        let mut eng = self.engine.lock().expect("engine mutex");
        eng.kill_account_now(account_id)?;
        let snap = eng.build_snapshot(!eng.is_running());
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        Ok(snap)
    }

    pub fn tile_windows_now(&self) -> usize {
        let mut eng = self.engine.lock().expect("engine mutex");
        eng.tile_windows_now()
    }

    pub fn focus_account_window(&self, account_id: &str) -> Result<(), String> {
        let eng = self.engine.lock().expect("engine mutex");
        let Some(slot) = eng.slots.iter().find(|s| s.profile.account_id == account_id) else {
            return Err("Account not found".to_string());
        };
        let Some(pid) = slot.pid else {
            return Err("Account has no running Roblox PID".to_string());
        };
        if eng.hooks.focus_pid(pid) {
            Ok(())
        } else {
            Err(format!("No visible Roblox window found for PID {pid}"))
        }
    }

    pub fn verify_all_cookies(&self) -> Vec<CookieCheckItem> {
        let mut profiles = self.store.load();
        let mut results = Vec::with_capacity(profiles.len());
        let mut any_profile_changed = false;

        for prof in &mut profiles {
            let label = prof.label();
            let account_id = prof.account_id.clone();
            let cookie = match self.store.decrypt_cookie(prof) {
                Ok(c) => c,
                Err(e) => {
                    results.push(CookieCheckItem {
                        account_id,
                        label,
                        valid: false,
                        is_auth_error: true,
                        detail: e,
                    });
                    continue;
                }
            };

            match self.auth.fetch_authenticated_user(&cookie) {
                Ok(user) => {
                    let uid = user.id.to_string();
                    if prof.user_id != uid
                        || prof.username != user.name
                        || prof.display_name != user.display_name
                    {
                        prof.user_id = uid;
                        prof.username = user.name.clone();
                        prof.display_name = user.display_name.clone();
                        any_profile_changed = true;
                    }
                    results.push(CookieCheckItem {
                        account_id,
                        label: prof.label(),
                        valid: true,
                        is_auth_error: false,
                        detail: format!("Valid (@{})", user.name),
                    });
                }
                Err(RobloxApiError::Auth(msg)) => {
                    results.push(CookieCheckItem {
                        account_id,
                        label,
                        valid: false,
                        is_auth_error: true,
                        detail: msg,
                    });
                }
                Err(RobloxApiError::RateLimited(msg) | RobloxApiError::Transient(msg)) => {
                    results.push(CookieCheckItem {
                        account_id,
                        label,
                        valid: false,
                        is_auth_error: false,
                        detail: msg,
                    });
                }
            }
        }

        if any_profile_changed {
            let _ = self.store.save(&profiles);
        }

        {
            let mut eng = self.engine.lock().expect("engine mutex");
            if any_profile_changed {
                eng.set_accounts(profiles);
            }
            for item in &results {
                if let Some(slot) = eng
                    .slots
                    .iter_mut()
                    .find(|s| s.profile.account_id == item.account_id)
                {
                    if item.valid {
                        slot.auth_failed = false;
                    } else if item.is_auth_error {
                        slot.auth_failed = true;
                        slot.status = "AUTH_ERROR".to_string();
                        slot.last_event = format!("Cookie invalid: {}", item.detail);
                    }
                }
            }
            let snap = eng.build_snapshot(!eng.is_running());
            *self.latest_snapshot.lock().expect("snap mutex") = snap;
        }

        let valid_count = results.iter().filter(|r| r.valid).count();
        let invalid_count = results.iter().filter(|r| r.is_auth_error).count();
        self.append_log(&format!(
            "Batch cookie check: {valid_count}/{} valid, {invalid_count} expired.",
            results.len()
        ));
        results
    }

    pub fn apply_eco_cpu_now(&self, mode: &str) -> usize {
        let pids = {
            let eng = self.engine.lock().expect("engine mutex");
            eng.hooks.get_pids()
        };
        let count = {
            let eng = self.engine.lock().expect("engine mutex");
            eng.hooks.apply_eco_cpu(&pids, mode)
        };
        self.append_log(&format!(
            "Applied CPU mode '{mode}' to {count} live Roblox process(es)."
        ));
        count
    }

    pub fn trim_roblox_memory_now(&self) -> RamTrimReport {
        let pids = {
            let eng = self.engine.lock().expect("engine mutex");
            eng.hooks.get_pids()
        };
        let rep = {
            let eng = self.engine.lock().expect("engine mutex");
            eng.hooks.trim_memory(&pids)
        };
        self.append_log(&format!(
            "RAM Trimmer: trimmed {} process(es), freed {} MB ({} MB -> {} MB).",
            rep.trimmed_count, rep.freed_mb, rep.before_mb, rep.after_mb
        ));
        rep
    }

    pub fn live_roblox_ram_summary(&self) -> (usize, u64) {
        let pids = get_roblox_pids();
        let mb = get_roblox_ram_usage_mb(&pids);
        (pids.len(), mb)
    }

    pub fn pause_all(&self) -> MultiWatchdogSnapshot {
        let snap = {
            let mut eng = self.engine.lock().expect("engine mutex");
            eng.pause_all();
            eng.inspect_snapshot()
        };
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        snap
    }

    pub fn resume_all(&self) -> MultiWatchdogSnapshot {
        let snap = {
            let mut eng = self.engine.lock().expect("engine mutex");
            eng.resume_all();
            eng.inspect_snapshot()
        };
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        snap
    }

    pub fn rejoin_accounts(&self, ids: &[String]) -> usize {
        let mut eng = self.engine.lock().expect("engine mutex");
        let now = eng.hooks.clock_mono();
        let n = eng.slots.len();
        let mut count = 0usize;
        for i in 0..n {
            if ids.iter().any(|id| id == &eng.slots[i].profile.account_id) {
                eng.slots[i].profile.enabled = true;
                eng.slots[i].fatal_paused = false;
                eng.slots[i].auth_failed = false;
                eng.slots[i].extra_cooldown_until = None;
                if eng.trigger_slot_relaunch(i, "Manual batch rejoin", now, true, true, true, "", "") {
                    count += 1;
                }
            }
        }
        eng.persist_profiles();
        let snap = eng.build_snapshot(!eng.is_running());
        *self.latest_snapshot.lock().expect("snap mutex") = snap;
        count
    }

    pub fn pause_accounts(&self, ids: &[String], kill_running: bool) -> MultiWatchdogSnapshot {
        let mut list = self.store.load();
        for acc in &mut list {
            if ids.iter().any(|id| id == &acc.account_id) {
                acc.enabled = false;
            }
        }
        let _ = self.store.save(&list);
        let snap = {
            let mut eng = self.engine.lock().expect("engine mutex");
            if kill_running {
                for id in ids {
                    let _ = eng.kill_account_now(id);
                }
            } else {
                eng.set_accounts(list);
            }
            eng.inspect_snapshot()
        };
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        snap
    }

    pub fn resume_accounts(&self, ids: &[String]) -> MultiWatchdogSnapshot {
        let mut list = self.store.load();
        for acc in &mut list {
            if ids.iter().any(|id| id == &acc.account_id) {
                acc.enabled = true;
            }
        }
        let _ = self.store.save(&list);
        let snap = {
            let mut eng = self.engine.lock().expect("engine mutex");
            eng.set_accounts(list);
            eng.inspect_snapshot()
        };
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        snap
    }

    pub fn reset_account_fatal_and_launch(&self, account_id: &str) -> Result<MultiWatchdogSnapshot, String> {
        let mut list = self.store.load();
        if let Some(acc) = list.iter_mut().find(|a| a.account_id == account_id) {
            acc.enabled = true;
        }
        let _ = self.store.save(&list);
        let mut eng = self.engine.lock().expect("engine mutex");
        eng.set_accounts(list);
        if let Some(slot) = eng.slots.iter_mut().find(|s| s.profile.account_id == account_id) {
            slot.fatal_paused = false;
            slot.auth_failed = false;
            slot.consecutive_failures = 0;
            slot.extra_cooldown_until = None;
        }
        eng.launch_account_now(account_id, "", "", true)?;
        let snap = eng.build_snapshot(!eng.is_running());
        *self.latest_snapshot.lock().expect("snap mutex") = snap.clone();
        Ok(snap)
    }

    pub fn capture_account_window_rect(&self, account_id: &str) -> Result<AccountWindowRect, String> {
        let pid = {
            let eng = self.engine.lock().expect("engine mutex");
            eng.slots
                .iter()
                .find(|s| s.profile.account_id == account_id)
                .and_then(|s| s.pid)
        };
        let Some(p) = pid else {
            return Err("Account has no running Roblox window to capture".to_string());
        };
        capture_roblox_window_rect(p)
            .ok_or_else(|| "Could not capture visible window bounds for this account".to_string())
    }
}
