use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::NaiveDateTime;
use regex::Regex;

const POST_TELEPORT_CLEANUP_WINDOW_SEC: f64 = 15.0;

fn extract_roblox_log_uptime(line: &str) -> Option<f64> {
    let mut parts = line.splitn(3, ',');
    let iso = parts.next()?;
    let uptime_str = parts.next()?;
    if iso.len() >= 20 && iso.ends_with('Z') && iso.contains('T') {
        let v = uptime_str.trim().parse::<f64>().ok()?;
        if v.is_finite() {
            return Some(v);
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct LogState {
    pub state: String, // UNKNOWN | JOINING | IN_GAME | TELEPORTING | DISCONNECTED | HOME_APP
    pub place_id: String,
    pub universe_id: String,
    pub last_event_text: String,
    pub state_since: f64,
    pub ever_connected: bool,
    pub last_reason: String,
    pub game_loaded: bool,
    pub load_stall_warning: String,
    pub load_stall_since: f64,
    pub same_account_conflict: bool,
    pub disconnect_code: Option<u32>,
    pub fatal_status: Option<String>,
    pub backoff_cooldown_sec: Option<u64>,
    pub fast_rejoin_grace_sec: Option<f64>,
}

impl LogState {
    pub fn new(now: f64) -> Self {
        Self {
            state: "UNKNOWN".to_string(),
            place_id: String::new(),
            universe_id: String::new(),
            last_event_text: "Initialized".to_string(),
            state_since: now,
            ever_connected: false,
            last_reason: String::new(),
            game_loaded: false,
            load_stall_warning: String::new(),
            load_stall_since: 0.0,
            same_account_conflict: false,
            disconnect_code: None,
            fatal_status: None,
            backoff_cooldown_sec: None,
            fast_rejoin_grace_sec: None,
        }
    }
}

struct ParserRegexes {
    joining: Regex,
    loadtime: Regex,
    conn_accepted: Regex,
    do_teleport: Regex,
    critical_settings_error: Regex,
    flags_loaded: Regex,
    same_account: Regex,
    outdated: Regex,
    restricted: Regex,
    teleport_failed: Regex,
    send_disconnect: Regex,
    disconnect_rx: Regex,
    lost_reason: Regex,
    network_conn_lost: Regex,
    client_disconnect: Regex,
    home_app: Regex,
    error_prompt: Regex,
    game_loaded: Regex,
    load_stall_warn: Regex,
}

fn regexes() -> &'static ParserRegexes {
    use std::sync::OnceLock;
    static CELL: OnceLock<ParserRegexes> = OnceLock::new();
    CELL.get_or_init(|| ParserRegexes {
        joining: Regex::new(r"! Joining game '[^']+' place (\d+)").expect("re"),
        loadtime: Regex::new(r"Report game_join_loadtime:\s*placeid:(\d+).*?universeid:(\d+)")
            .expect("re"),
        conn_accepted: Regex::new(r"\[DFLog::NetworkClient\]\s*Connection accepted from")
            .expect("re"),
        do_teleport: Regex::new(r"UgcExperienceController:\s*doTeleport").expect("re"),
        critical_settings_error: Regex::new(
            r"(?i)Failed to download or apply critical settings(?:[^\r\n]*?Error info:\s*(.+))?|fetch flag exception:\s*(.+)",
        )
        .expect("re"),
        flags_loaded: Regex::new(
            r"\[FLog::FlagFetchingStarterModule\]\s*Successfully loaded flags",
        )
        .expect("re"),
        same_account: Regex::new(
            r"(?i)same account launched|joined a? ?game from another device|account launched experience from different device|\breason:\s*(264|273|276)\b",
        )
        .expect("re"),
        outdated: Regex::new(
            r"(?i)version of Roblox may be out of date|\b(?:reason:|ErrorCode\D+)(280)\b",
        )
        .expect("re"),
        restricted: Regex::new(
            r"(?i)account has been (?:deleted|banned|moderated|terminated)|you have been banned from this experience|permanently banned|\b(?:reason:|ErrorCode\D+)(600|610)\b",
        )
        .expect("re"),
        teleport_failed: Regex::new(
            r"(?i)TeleportFailed|Teleport failed|Unable to join game|Place is restricted|\b(?:reason:|ErrorCode\D+)(769|770|771|772|773)\b",
        )
        .expect("re"),
        send_disconnect: Regex::new(r"Sending disconnect with reason:\s*(\d+)").expect("re"),
        disconnect_rx: Regex::new(
            r"(?:Disconnect reason received|Disconnection Notification\. Reason):\s*(\d+)",
        )
        .expect("re"),
        lost_reason: Regex::new(r"Lost connection with reason\s*:").expect("re"),
        network_conn_lost: Regex::new(r"\[FLog::Network\]\s*Connection lost").expect("re"),
        client_disconnect: Regex::new(r"\[DFLog::NetworkClient\]\s*Client:Disconnect").expect("re"),
        home_app: Regex::new(
            r"returnToLuaApp|UgcExperienceController:\s*finalized|leaveUGCGameInternal|destroyLuaApp:\s*\(stage:UGCGame\)",
        )
        .expect("re"),
        error_prompt: Regex::new(
            r"(?i)ErrorPrompt|Disconnected from|ConnectionAttemptFailed|Failed to connect to the Game|\bID=17\b|JoinError|\bErrorCode\D+(26\d|27\d|28\d|29\d|52\d|53\d|600|610|769|77[0-3])\b",
        )
        .expect("re"),
        game_loaded: Regex::new(r"\[FLog::CreatorOutput\]\s*(?:Character loaded\.|on player respawn)")
            .expect("re"),
        load_stall_warn: Regex::new(
            r#"Infinite yield possible on '(Workspace:WaitForChild\("_MAP_CONFIG"\)|Players\.[^']+\.PlayerGui:WaitForChild\("_R"\))'"#,
        )
        .expect("re"),
    })
}

pub struct LogStateParser {
    pub info: LogState,
    current_path: Option<PathBuf>,
    offset: u64,
    remainder: String,
    teleport_in_progress: bool,
    teleport_cleanup_seen_after_join: bool,
    post_teleport_cleanup_until: Option<f64>,
    post_teleport_accepted_uptime: Option<f64>,
}

impl LogStateParser {
    pub fn new(now: f64) -> Self {
        Self {
            info: LogState::new(now),
            current_path: None,
            offset: 0,
            remainder: String::new(),
            teleport_in_progress: false,
            teleport_cleanup_seen_after_join: false,
            post_teleport_cleanup_until: None,
            post_teleport_accepted_uptime: None,
        }
    }

    pub fn reset(&mut self, now: f64, initial_state: &str) {
        self.info = LogState::new(now);
        self.info.state = initial_state.to_string();
        self.current_path = None;
        self.offset = 0;
        self.remainder.clear();
        self.teleport_in_progress = false;
        self.teleport_cleanup_seen_after_join = false;
        self.post_teleport_cleanup_until = None;
        self.post_teleport_accepted_uptime = None;
    }

    fn set_state(
        &mut self,
        new_state: &str,
        now: f64,
        event: String,
        reason: &str,
        preserve_since_if_same: bool,
    ) {
        if !(preserve_since_if_same && self.info.state == new_state) {
            self.info.state_since = now;
        }
        self.info.state = new_state.to_string();
        self.info.last_event_text = event;
        if !reason.is_empty() || new_state == "IN_GAME" {
            self.info.last_reason = reason.to_string();
        }
        if new_state == "IN_GAME" || new_state == "JOINING" {
            self.info.same_account_conflict = false;
            self.info.disconnect_code = None;
            self.info.fatal_status = None;
            self.info.backoff_cooldown_sec = None;
            self.info.fast_rejoin_grace_sec = None;
        }
        if new_state == "DISCONNECTED" || new_state == "HOME_APP" {
            self.teleport_in_progress = false;
            self.teleport_cleanup_seen_after_join = false;
            self.post_teleport_cleanup_until = None;
            self.post_teleport_accepted_uptime = None;
        }
    }

    fn apply_error_code(&mut self, code: u32, now: f64, fallback_event: Option<&str>) {
        if code == 285 {
            self.teleport_in_progress = true;
            self.teleport_cleanup_seen_after_join = false;
            self.post_teleport_cleanup_until = None;
            self.post_teleport_accepted_uptime = None;
            self.set_state(
                "TELEPORTING",
                now,
                "Teleport transfer (reason 285)".to_string(),
                "",
                true,
            );
            return;
        }

        self.info.disconnect_code = Some(code);
        match code {
            264 | 273 | 276 => {
                self.info.same_account_conflict = true;
                self.info.fast_rejoin_grace_sec = Some(3.0);
                self.set_state(
                    "DISCONNECTED",
                    now,
                    format!("Same account conflict ({code})"),
                    &format!("reason {code}"),
                    true,
                );
            }
            278 => {
                self.info.fast_rejoin_grace_sec = Some(5.0);
                self.set_state(
                    "DISCONNECTED",
                    now,
                    "Idle 20m kick (278)".to_string(),
                    "Idle 20m kick (278)",
                    true,
                );
            }
            280 => {
                self.info.fatal_status = Some("OUTDATED_CLIENT".to_string());
                self.set_state(
                    "DISCONNECTED",
                    now,
                    "Roblox client outdated (Error 280) — update required".to_string(),
                    "Error 280 (outdated)",
                    true,
                );
            }
            600 | 610 => {
                self.info.fatal_status = Some("ACCOUNT_RESTRICTED".to_string());
                self.set_state(
                    "DISCONNECTED",
                    now,
                    format!("Account restricted/banned (Error {code}) — auto-paused"),
                    &format!("Error {code}"),
                    true,
                );
            }
            268 => {
                self.info.backoff_cooldown_sec = Some(60);
                self.set_state(
                    "DISCONNECTED",
                    now,
                    "Unexpected client behavior (268)".to_string(),
                    "reason 268",
                    true,
                );
            }
            275 => {
                self.info.backoff_cooldown_sec = Some(90);
                self.set_state(
                    "DISCONNECTED",
                    now,
                    "Roblox maintenance (275)".to_string(),
                    "reason 275",
                    true,
                );
            }
            529 => {
                self.info.backoff_cooldown_sec = Some(60);
                self.set_state(
                    "DISCONNECTED",
                    now,
                    "Roblox service outage (529)".to_string(),
                    "reason 529",
                    true,
                );
            }
            524 | 525 | 533 => {
                self.info.backoff_cooldown_sec = Some(120);
                self.set_state(
                    "DISCONNECTED",
                    now,
                    format!("No permission / VIP restricted ({code})"),
                    &format!("reason {code}"),
                    true,
                );
            }
            769..=773 => {
                self.set_state(
                    "DISCONNECTED",
                    now,
                    format!("Teleport failed (Error {code})"),
                    &format!("Teleport error {code}"),
                    true,
                );
            }
            _ => {
                let ev = fallback_event
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("Disconnected (reason {code})"));
                let reason = format!("reason {code}");
                self.set_state("DISCONNECTED", now, ev, &reason, true);
            }
        }
    }

    pub fn feed_line(&mut self, line: &str, now: f64) -> &LogState {
        let text = line.trim();
        if text.is_empty() {
            return &self.info;
        }
        let log_uptime = extract_roblox_log_uptime(text);
        let rx = regexes();

        if let Some(cap) = rx.joining.captures(text) {
            self.info.place_id = cap.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
            self.info.game_loaded = false;
            self.info.load_stall_warning.clear();
            self.info.load_stall_since = 0.0;
            self.teleport_cleanup_seen_after_join = false;
            self.post_teleport_cleanup_until = None;
            self.post_teleport_accepted_uptime = None;
            let pid = self.info.place_id.clone();
            self.set_state("JOINING", now, format!("Joining place {pid}"), "", false);
            return &self.info;
        }

        if let Some(cap) = rx.loadtime.captures(text) {
            self.info.place_id = cap.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
            self.info.universe_id = cap.get(2).map(|m| m.as_str()).unwrap_or("").to_string();
            return &self.info;
        }

        if rx.conn_accepted.is_match(text) {
            self.info.ever_connected = true;
            if self.teleport_in_progress && !self.teleport_cleanup_seen_after_join {
                self.post_teleport_cleanup_until = Some(now + POST_TELEPORT_CLEANUP_WINDOW_SEC);
                self.post_teleport_accepted_uptime = log_uptime;
            } else {
                self.post_teleport_cleanup_until = None;
                self.post_teleport_accepted_uptime = None;
            }
            self.teleport_in_progress = false;
            self.teleport_cleanup_seen_after_join = false;
            let pid = if self.info.place_id.is_empty() {
                "?"
            } else {
                &self.info.place_id
            };
            let ev = format!("Connected (place {pid})");
            self.set_state("IN_GAME", now, ev, "", false);
            return &self.info;
        }

        if rx.do_teleport.is_match(text) {
            self.teleport_in_progress = true;
            self.teleport_cleanup_seen_after_join = false;
            self.post_teleport_cleanup_until = None;
            self.post_teleport_accepted_uptime = None;
            self.set_state("TELEPORTING", now, "Teleport initiated".to_string(), "", true);
            return &self.info;
        }

        if rx.flags_loaded.is_match(text) {
            if self.info.state == "DISCONNECTED"
                && self.info.last_reason.starts_with("Critical settings")
            {
                self.set_state(
                    "JOINING",
                    now,
                    "Critical settings loaded".to_string(),
                    "",
                    false,
                );
            }
            return &self.info;
        }

        if let Some(cap) = rx.critical_settings_error.captures(text) {
            let detail = cap
                .get(1)
                .or_else(|| cap.get(2))
                .map(|m| m.as_str().trim())
                .unwrap_or("");
            self.info.fast_rejoin_grace_sec = Some(3.0);
            let event = if detail.is_empty() {
                "Failed to download critical settings".to_string()
            } else {
                format!("Critical settings error ({detail})")
            };
            let reason = if detail.is_empty() {
                "Critical settings error".to_string()
            } else {
                format!("Critical settings error: {detail}")
            };
            self.set_state("DISCONNECTED", now, event, &reason, true);
            return &self.info;
        }

        if let Some(cap) = rx.restricted.captures(text) {
            let code = cap
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .unwrap_or(600);
            self.apply_error_code(code, now, Some("Account restricted/banned — auto-paused"));
            self.info.fatal_status = Some("ACCOUNT_RESTRICTED".to_string());
            return &self.info;
        }

        if let Some(cap) = rx.outdated.captures(text) {
            let code = cap
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .unwrap_or(280);
            self.apply_error_code(code, now, None);
            self.info.fatal_status = Some("OUTDATED_CLIENT".to_string());
            return &self.info;
        }

        if let Some(cap) = rx.same_account.captures(text) {
            let code = cap
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .unwrap_or(273);
            self.apply_error_code(code, now, Some("Same account conflict (264/273/276)"));
            return &self.info;
        }

        if let Some(cap) = rx.teleport_failed.captures(text) {
            let code = cap
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .unwrap_or(773);
            self.apply_error_code(code, now, Some("Teleport failed (769-773)"));
            return &self.info;
        }

        if let Some(cap) = rx
            .send_disconnect
            .captures(text)
            .or_else(|| rx.disconnect_rx.captures(text))
        {
            if let Some(code) = cap.get(1).and_then(|m| m.as_str().parse::<u32>().ok()) {
                if code == 285 && self.info.state == "TELEPORTING" {
                    self.apply_error_code(285, now, None);
                } else {
                    self.apply_error_code(code, now, None);
                }
            }
            return &self.info;
        }

        if rx.lost_reason.is_match(text) {
            self.set_state(
                "DISCONNECTED",
                now,
                "Lost connection".to_string(),
                "Lost connection",
                true,
            );
            return &self.info;
        }

        if rx.network_conn_lost.is_match(text) {
            if self.info.state == "TELEPORTING" || self.info.state == "JOINING" {
                self.info.last_event_text = "Server transition disconnect".to_string();
            } else {
                self.set_state(
                    "DISCONNECTED",
                    now,
                    "Connection lost".to_string(),
                    "Connection lost",
                    true,
                );
            }
            return &self.info;
        }

        if rx.client_disconnect.is_match(text) {
            if self.info.state == "TELEPORTING" {
                self.info.last_event_text = "Server transition disconnect".to_string();
            } else if self.info.state == "JOINING" {
                if self.teleport_in_progress {
                    self.teleport_cleanup_seen_after_join = true;
                }
                self.info.last_event_text = "Server transition disconnect".to_string();
            } else if self.info.state == "IN_GAME" && self.post_teleport_cleanup_until.is_some() {
                let within_window = match (self.post_teleport_accepted_uptime, log_uptime) {
                    (Some(acc_up), Some(cur_up)) => {
                        cur_up >= acc_up && (cur_up - acc_up) <= POST_TELEPORT_CLEANUP_WINDOW_SEC
                    }
                    _ => self.post_teleport_cleanup_until.is_some_and(|until| now <= until),
                };
                self.post_teleport_cleanup_until = None;
                self.post_teleport_accepted_uptime = None;
                if !within_window {
                    self.set_state(
                        "DISCONNECTED",
                        now,
                        "Connection lost".to_string(),
                        "Connection lost",
                        true,
                    );
                }
            } else {
                self.set_state(
                    "DISCONNECTED",
                    now,
                    "Connection lost".to_string(),
                    "Connection lost",
                    true,
                );
            }
            return &self.info;
        }

        if let Some(cap) = rx.error_prompt.captures(text) {
            if let Some(code) = cap.get(1).and_then(|m| m.as_str().parse::<u32>().ok()) {
                self.apply_error_code(code, now, None);
            } else {
                self.set_state(
                    "DISCONNECTED",
                    now,
                    "Connection/ErrorPrompt detected".to_string(),
                    "ErrorPrompt",
                    true,
                );
            }
            return &self.info;
        }

        if rx.home_app.is_match(text) {
            self.set_state(
                "HOME_APP",
                now,
                "Returned to Roblox App".to_string(),
                "Returned to Roblox App",
                true,
            );
            return &self.info;
        }

        if rx.game_loaded.is_match(text) {
            self.info.game_loaded = true;
            self.info.load_stall_warning.clear();
            self.info.load_stall_since = 0.0;
            self.post_teleport_cleanup_until = None;
            self.post_teleport_accepted_uptime = None;
            if self.info.state == "IN_GAME" {
                let pid = if self.info.place_id.is_empty() {
                    "?"
                } else {
                    &self.info.place_id
                };
                self.info.last_event_text = format!("Loaded (place {pid})");
            }
            return &self.info;
        }

        if !self.info.game_loaded
            && (self.info.state == "IN_GAME" || self.info.state == "JOINING")
        {
            if let Some(cap) = rx.load_stall_warn.captures(text) {
                let inner = cap.get(1).map(|m| m.as_str()).unwrap_or("");
                let target = if inner.contains("_MAP_CONFIG") {
                    "_MAP_CONFIG"
                } else {
                    "PlayerGui._R"
                };
                if self.info.load_stall_warning.is_empty() {
                    self.info.load_stall_since = now;
                }
                self.info.load_stall_warning = target.to_string();
            }
        }

        &self.info
    }

    pub fn poll_file(&mut self, path: Option<&Path>, now: f64) -> &LogState {
        let Some(p) = path else {
            return &self.info;
        };
        if !p.exists() {
            return &self.info;
        }
        let resolved = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if self.current_path.as_ref() != Some(&resolved) {
            self.reset(now, "UNKNOWN");
            self.current_path = Some(resolved.clone());
        }
        let Ok(meta) = fs::metadata(&resolved) else {
            return &self.info;
        };
        let size = meta.len();
        if size < self.offset {
            self.offset = 0;
            self.remainder.clear();
        }
        if size == self.offset {
            return &self.info;
        }
        let Ok(mut f) = File::open(&resolved) else {
            return &self.info;
        };
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return &self.info;
        }
        let mut buf = Vec::new();
        if f.read_to_end(&mut buf).is_err() {
            return &self.info;
        }
        self.offset += buf.len() as u64;
        let chunk = String::from_utf8_lossy(&buf);
        let data = format!("{}{chunk}", self.remainder);
        self.remainder.clear();

        let mut start = 0usize;
        let bytes = data.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                let line = &data[start..i];
                self.feed_line(line, now);
                start = i + 1;
            }
        }
        if start < data.len() {
            self.remainder = data[start..].to_string();
        }
        &self.info
    }
}

pub fn evaluate_loading_stall(
    info: &LogState,
    now: f64,
    load_timeout_sec: f64,
    stall_grace_sec: f64,
    default_universe_id: &str,
) -> (Option<String>, Option<String>) {
    if info.state != "IN_GAME" || info.game_loaded {
        return (None, None);
    }
    if !info.load_stall_warning.is_empty() {
        let stall_since = if info.load_stall_since > 0.0 {
            info.load_stall_since
        } else {
            info.state_since
        };
        let stall_elapsed = (now - stall_since).max(0.0);
        if stall_grace_sec <= 0.0 {
            return (
                None,
                Some(format!(
                    "Loading ({}) ({}s)",
                    info.load_stall_warning, stall_elapsed as u64
                )),
            );
        }
        let grace = stall_grace_sec.max(5.0);
        if stall_elapsed >= grace {
            return (
                Some(format!("Stuck on loading screen ({})", info.load_stall_warning)),
                None,
            );
        }
        return (
            None,
            Some(format!(
                "Loading slow ({}) ({}s/{}s)",
                info.load_stall_warning,
                stall_elapsed as u64,
                grace as u64
            )),
        );
    }
    if info.universe_id == default_universe_id {
        let load_elapsed = (now - info.state_since).max(0.0);
        let pid = if info.place_id.is_empty() {
            "?"
        } else {
            &info.place_id
        };
        if load_timeout_sec <= 0.0 {
            return (
                None,
                Some(format!("Loading map (place {pid}) ({}s)", load_elapsed as u64)),
            );
        }
        let timeout = load_timeout_sec.max(15.0);
        if load_elapsed >= timeout {
            return (
                Some("Stuck on loading screen (character never loaded)".to_string()),
                None,
            );
        }
        return (
            None,
            Some(format!(
                "Loading map (place {pid}) ({}s/{}s)",
                load_elapsed as u64, timeout as u64
            )),
        );
    }
    (None, None)
}

#[derive(Debug, Clone)]
pub struct LogFileMetadata {
    pub path: PathBuf,
    pub mtime: f64,
    pub created_utc: Option<f64>,
    pub btid: String,
    pub rbxuid: String,
    pub is_tray: bool,
    pub is_closed: bool,
}

pub fn scan_roblox_log_metadata(path: &Path) -> LogFileMetadata {
    use std::sync::OnceLock;
    static RE_TS: OnceLock<Regex> = OnceLock::new();
    static RE_BTID: OnceLock<Regex> = OnceLock::new();
    static RE_UID: OnceLock<Regex> = OnceLock::new();
    static RE_LT_UID: OnceLock<Regex> = OnceLock::new();

    let re_ts = RE_TS.get_or_init(|| Regex::new(r"_(\d{8}T\d{6})Z_Player_").expect("re"));
    let re_btid =
        RE_BTID.get_or_init(|| Regex::new(r"(?:websiteBTId is|BTID is overriden to)\s+(\d+)").expect("re"));
    let re_uid = RE_UID.get_or_init(|| {
        Regex::new(r"Engine => Native set RBXEventTrackerV2 as [^\r\n]*\brbxuid=(\d+)").expect("re")
    });
    let re_lt_uid = RE_LT_UID.get_or_init(|| {
        Regex::new(r"Report game_join_loadtime:[^\r\n]*\buserid:(\d+)").expect("re")
    });

    let meta = fs::metadata(path).ok();
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let file_len = meta.as_ref().map(|m| m.len()).unwrap_or(0);

    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let created_utc = re_ts
        .captures(&fname)
        .and_then(|c| c.get(1))
        .and_then(|m| NaiveDateTime::parse_from_str(m.as_str(), "%Y%m%dT%H%M%S").ok())
        .map(|dt| dt.and_utc().timestamp() as f64);

    let mut head_buf = vec![0u8; 65536];
    let (head, tail) = match File::open(path) {
        Ok(mut f) => {
            let n = f.read(&mut head_buf).unwrap_or(0);
            let h = String::from_utf8_lossy(&head_buf[..n]).to_string();
            let t = if file_len > 0 {
                let tail_start = file_len.saturating_sub(4096);
                if f.seek(SeekFrom::Start(tail_start)).is_ok() {
                    let mut tail_buf = Vec::new();
                    let _ = f.read_to_end(&mut tail_buf);
                    String::from_utf8_lossy(&tail_buf).to_string()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            (h, t)
        }
        Err(_) => {
            return LogFileMetadata {
                path: path.to_path_buf(),
                mtime,
                created_utc,
                btid: String::new(),
                rbxuid: String::new(),
                is_tray: false,
                is_closed: false,
            }
        }
    };

    let is_tray = if !head.contains("! Joining game") && !head.contains("launchUGCGame") {
        head.contains("AppState/Tray")
            || head.contains("[FLog::Systray] Systray initialized in sync mode")
            || head.contains("Failed to send deeplink")
    } else {
        false
    };

    let is_closed = tail.contains("destroy controllers")
        || tail.contains("SessionTransitionFSM] Tearing down")
        || tail.contains("Platform handler was destroyed")
        || tail.contains("AppPlatformQoSEmergencyHandler was destroyed")
        || tail.contains("ShutdownGame");

    let btid = re_btid
        .captures_iter(&head)
        .last()
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();

    let lt_uid = re_lt_uid
        .captures_iter(&head)
        .last()
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let eng_uid = re_uid
        .captures_iter(&head)
        .last()
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let rbxuid = lt_uid.or(eng_uid).unwrap_or_default();

    LogFileMetadata {
        path: path.to_path_buf(),
        mtime,
        created_utc,
        btid,
        rbxuid,
        is_tray,
        is_closed,
    }
}

pub fn list_roblox_player_logs(log_dir: &Path, limit: usize) -> Vec<LogFileMetadata> {
    let Ok(rd) = fs::read_dir(log_dir) else {
        return Vec::new();
    };
    let mut files: Vec<(f64, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.ends_with(".log")
            && name.contains("Player")
            && !name.contains("CrashHandler")
            && !name.contains("Installer")
        {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            files.push((mtime, p));
        }
    }
    files.sort_by(|a, b| b.0.total_cmp(&a.0));
    files
        .into_iter()
        .take(limit)
        .map(|(_, p)| scan_roblox_log_metadata(&p))
        .collect()
}
