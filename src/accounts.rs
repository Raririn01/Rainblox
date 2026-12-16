use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::win32::{protect_secret, unprotect_secret};

fn default_true() -> bool {
    true
}

fn default_join_mode() -> String {
    "auto".to_string()
}

fn de_opt_pos_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    if let Some(n) = v.as_u64() {
        return Ok(if n >= 1 { Some(n) } else { None });
    }
    if let Some(f) = v.as_f64() {
        let n = f as i64;
        return Ok(if n >= 1 { Some(n as u64) } else { None });
    }
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if t.is_empty() {
            return Ok(None);
        }
        if let Ok(f) = t.parse::<f64>() {
            let n = f as i64;
            return Ok(if n >= 1 { Some(n as u64) } else { None });
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AccountWindowRect {
    pub monitor: usize,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Default for AccountWindowRect {
    fn default() -> Self {
        Self {
            monitor: 0,
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        }
    }
}

impl AccountWindowRect {
    pub fn normalize(&mut self) {
        self.width = self.width.clamp(320, 7680);
        self.height = self.height.clamp(240, 4320);
        self.x = self.x.clamp(-7680, 7680);
        self.y = self.y.clamp(-4320, 4320);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountProfile {
    pub account_id: String,
    pub alias: String,
    pub username: String,
    pub display_name: String,
    pub user_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub place_id: String,
    pub private_server_url: String,
    pub encrypted_cookie: String,
    pub last_used_at: f64,
    pub game_preset_id: String,
    #[serde(default = "default_join_mode")]
    pub join_mode: String,
    pub job_id: String,
    #[serde(deserialize_with = "de_opt_pos_u64")]
    pub disconnect_grace_sec: Option<u64>,
    #[serde(deserialize_with = "de_opt_pos_u64")]
    pub teleport_grace_sec: Option<u64>,
    #[serde(deserialize_with = "de_opt_pos_u64")]
    pub relaunch_cooldown_sec: Option<u64>,
    #[serde(deserialize_with = "de_opt_pos_u64")]
    pub join_timeout_sec: Option<u64>,
    pub max_retries: u32,
    pub periodic_restart_min: u32,
    pub group_tag: String,
    #[serde(default)]
    pub window_slot: Option<usize>,
    #[serde(default)]
    pub window_rect: Option<AccountWindowRect>,
}

impl Default for AccountProfile {
    fn default() -> Self {
        Self {
            account_id: Self::new_id(),
            alias: String::new(),
            username: String::new(),
            display_name: String::new(),
            user_id: String::new(),
            enabled: true,
            place_id: String::new(),
            private_server_url: String::new(),
            encrypted_cookie: String::new(),
            last_used_at: 0.0,
            game_preset_id: String::new(),
            join_mode: "auto".to_string(),
            job_id: String::new(),
            disconnect_grace_sec: None,
            teleport_grace_sec: None,
            relaunch_cooldown_sec: None,
            join_timeout_sec: None,
            max_retries: 0,
            periodic_restart_min: 0,
            group_tag: String::new(),
            window_slot: None,
            window_rect: None,
        }
    }
}

impl AccountProfile {
    pub fn new_id() -> String {
        let u = Uuid::new_v4().simple().to_string();
        u[..10].to_string()
    }

    pub fn label(&self) -> String {
        if !self.alias.trim().is_empty()
            && !self.username.trim().is_empty()
            && !self.alias.eq_ignore_ascii_case(&self.username)
        {
            format!("{} ({})", self.alias.trim(), self.username.trim())
        } else if !self.alias.trim().is_empty() {
            self.alias.trim().to_string()
        } else if !self.username.trim().is_empty() {
            self.username.trim().to_string()
        } else {
            self.account_id.clone()
        }
    }

    pub fn normalize(&mut self) {
        if self.account_id.trim().is_empty() {
            self.account_id = Self::new_id();
        } else {
            self.account_id = self.account_id.trim().to_string();
        }
        self.alias = self.alias.trim().to_string();
        self.username = self.username.trim().to_string();
        self.display_name = self.display_name.trim().to_string();
        self.user_id = self.user_id.trim().to_string();
        self.place_id = self.place_id.trim().to_string();
        self.private_server_url = self.private_server_url.trim().to_string();
        self.encrypted_cookie = self.encrypted_cookie.trim().to_string();
        self.game_preset_id = self.game_preset_id.trim().to_string();
        let jm = self.join_mode.trim().to_ascii_lowercase();
        self.join_mode = if matches!(jm.as_str(), "auto" | "public" | "private" | "job") {
            jm
        } else {
            "auto".to_string()
        };
        self.job_id = self.job_id.trim().to_string();
        self.group_tag = self.group_tag.trim().to_string();
        self.window_slot = self.window_slot.filter(|s| (1..=16).contains(s));
        if let Some(ref mut r) = self.window_rect {
            r.normalize();
        }
    }
}

pub fn normalize_cookie(raw: &str) -> String {
    let mut text = raw.trim().to_string();
    if text.len() >= 2
        && ((text.starts_with('"') && text.ends_with('"'))
            || (text.starts_with('\'') && text.ends_with('\'')))
    {
        text = text[1..text.len() - 1].trim().to_string();
    }
    if text.len() >= 7 && text[..7].eq_ignore_ascii_case("cookie:") {
        text = text[7..].trim().to_string();
    }
    if let Some(rest) = text.strip_prefix(".ROBLOSECURITY=") {
        text = rest.to_string();
    } else if let Some(idx) = text.find(".ROBLOSECURITY=") {
        text = text[idx + ".ROBLOSECURITY=".len()..].to_string();
    }
    if let Some((before_semi, _)) = text.split_once(';') {
        text = before_semi.to_string();
    }
    text = text.trim().to_string();
    if text.len() >= 2
        && ((text.starts_with('"') && text.ends_with('"'))
            || (text.starts_with('\'') && text.ends_with('\'')))
    {
        text = text[1..text.len() - 1].trim().to_string();
    }
    text
}

#[derive(Debug, Serialize, Deserialize)]
struct AccountsFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    accounts: Vec<AccountProfile>,
}

fn default_version() -> u32 {
    1
}

#[derive(Clone)]
pub struct AccountStore {
    pub path: PathBuf,
    protect_fn: fn(&str) -> Result<String, String>,
    unprotect_fn: fn(&str) -> Result<String, String>,
}

impl AccountStore {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            protect_fn: protect_secret,
            unprotect_fn: unprotect_secret,
        }
    }

    pub fn with_crypto(
        path: &Path,
        protect_fn: fn(&str) -> Result<String, String>,
        unprotect_fn: fn(&str) -> Result<String, String>,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            protect_fn,
            unprotect_fn,
        }
    }

    pub fn encrypt_cookie(&self, raw_cookie: &str) -> Result<String, String> {
        let clean = normalize_cookie(raw_cookie);
        if clean.is_empty() {
            return Err("Cookie cannot be empty".to_string());
        }
        (self.protect_fn)(&clean)
    }

    pub fn decrypt_cookie(&self, profile: &AccountProfile) -> Result<String, String> {
        if profile.encrypted_cookie.is_empty() {
            return Err(format!("No stored cookie for account {}", profile.label()));
        }
        (self.unprotect_fn)(&profile.encrypted_cookie)
            .map_err(|e| format!("Failed to decrypt cookie for {}: {e}", profile.label()))
    }

    pub fn load(&self) -> Vec<AccountProfile> {
        if !self.path.exists() {
            return Vec::new();
        }
        let Ok(raw) = fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let mut items: Vec<AccountProfile> =
            if let Ok(wrapped) = serde_json::from_str::<AccountsFile>(&raw) {
                wrapped.accounts
            } else if let Ok(list) = serde_json::from_str::<Vec<AccountProfile>>(&raw) {
                list
            } else {
                return Vec::new();
            };
        for acc in &mut items {
            acc.normalize();
        }
        items
    }

    pub fn save(&self, accounts: &[AccountProfile]) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let mut cleaned: Vec<AccountProfile> = accounts.to_vec();
        for acc in &mut cleaned {
            acc.normalize();
        }
        let payload = AccountsFile {
            version: 1,
            accounts: cleaned,
        };
        let json_str = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())? + "\n";
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json_str).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &self.path).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn upsert(&self, mut profile: AccountProfile) -> Result<Vec<AccountProfile>, String> {
        profile.normalize();
        let mut accounts = self.load();
        let idx = accounts.iter().position(|a| {
            (!profile.user_id.is_empty() && a.user_id == profile.user_id)
                || a.account_id == profile.account_id
        });
        if let Some(i) = idx {
            let existing_id = accounts[i].account_id.clone();
            if !profile.user_id.is_empty() && accounts[i].user_id == profile.user_id {
                profile.account_id = existing_id;
            }
            accounts[i] = profile;
        } else {
            accounts.push(profile);
        }
        self.save(&accounts)?;
        Ok(accounts)
    }

    pub fn remove(&self, account_id: &str) -> Result<Vec<AccountProfile>, String> {
        let accounts: Vec<AccountProfile> = self
            .load()
            .into_iter()
            .filter(|a| a.account_id != account_id)
            .collect();
        self.save(&accounts)?;
        Ok(accounts)
    }
}
