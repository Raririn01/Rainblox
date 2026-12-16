use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::accounts::{AccountProfile, AccountWindowRect};
use crate::config::{normalize_config, AppConfig};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WorkspaceAccountState {
    pub account_id: String,
    pub enabled: bool,
    pub game_preset_id: String,
    pub place_id: String,
    pub private_server_url: String,
    pub join_mode: String,
    pub job_id: String,
    pub group_tag: String,
    pub window_slot: Option<usize>,
    pub window_rect: Option<AccountWindowRect>,
    pub disconnect_grace_sec: Option<u64>,
    pub teleport_grace_sec: Option<u64>,
    pub relaunch_cooldown_sec: Option<u64>,
    pub join_timeout_sec: Option<u64>,
    pub max_retries: u32,
    pub periodic_restart_min: u32,
}

impl Default for WorkspaceAccountState {
    fn default() -> Self {
        Self {
            account_id: String::new(),
            enabled: true,
            game_preset_id: String::new(),
            place_id: String::new(),
            private_server_url: String::new(),
            join_mode: "auto".to_string(),
            job_id: String::new(),
            group_tag: String::new(),
            window_slot: None,
            window_rect: None,
            disconnect_grace_sec: None,
            teleport_grace_sec: None,
            relaunch_cooldown_sec: None,
            join_timeout_sec: None,
            max_retries: 0,
            periodic_restart_min: 0,
        }
    }
}

impl From<&AccountProfile> for WorkspaceAccountState {
    fn from(p: &AccountProfile) -> Self {
        Self {
            account_id: p.account_id.clone(),
            enabled: p.enabled,
            game_preset_id: p.game_preset_id.clone(),
            place_id: p.place_id.clone(),
            private_server_url: p.private_server_url.clone(),
            join_mode: p.join_mode.clone(),
            job_id: p.job_id.clone(),
            group_tag: p.group_tag.clone(),
            window_slot: p.window_slot,
            window_rect: p.window_rect.clone(),
            disconnect_grace_sec: p.disconnect_grace_sec,
            teleport_grace_sec: p.teleport_grace_sec,
            relaunch_cooldown_sec: p.relaunch_cooldown_sec,
            join_timeout_sec: p.join_timeout_sec,
            max_retries: p.max_retries,
            periodic_restart_min: p.periodic_restart_min,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceProfile {
    pub id: String,
    pub name: String,
    pub description: String,
    pub updated_at: String,
    pub config: AppConfig,
    pub accounts: Vec<WorkspaceAccountState>,
}

impl Default for WorkspaceProfile {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            updated_at: String::new(),
            config: AppConfig::default(),
            accounts: Vec::new(),
        }
    }
}

pub fn sanitize_workspace_id(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        let short = &Uuid::new_v4().simple().to_string()[..8];
        format!("ws-{short}")
    } else if slug.len() > 40 {
        slug.truncate(40);
        slug.trim_end_matches('-').to_string()
    } else {
        slug
    }
}

#[derive(Clone)]
pub struct WorkspaceManager {
    pub dir: PathBuf,
}

impl WorkspaceManager {
    pub fn new(base_dir: &Path) -> Self {
        Self {
            dir: base_dir.join("workspaces"),
        }
    }

    fn workspace_path(&self, id: &str) -> Result<PathBuf, String> {
        let trimmed = id.trim();
        if trimmed.is_empty()
            || trimmed.contains("..")
            || trimmed.contains('/')
            || trimmed.contains('\\')
        {
            return Err("Invalid workspace ID".to_string());
        }
        Ok(self.dir.join(format!("{trimmed}.json")))
    }

    pub fn list(&self) -> Vec<WorkspaceProfile> {
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(mut ws) = serde_json::from_str::<WorkspaceProfile>(&raw) {
                    ws.config = normalize_config(ws.config);
                    if ws.id.trim().is_empty() {
                        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                            ws.id = stem.to_string();
                        }
                    }
                    out.push(ws);
                }
            }
        }
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        out
    }

    pub fn save_workspace(
        &self,
        id: Option<&str>,
        name: &str,
        description: &str,
        cfg: &AppConfig,
        accounts: &[AccountProfile],
    ) -> Result<WorkspaceProfile, String> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err("Workspace name cannot be empty".to_string());
        }
        let ws_id = match id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(existing) => existing.to_string(),
            None => sanitize_workspace_id(clean_name),
        };
        let path = self.workspace_path(&ws_id)?;
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;

        let mut clean_cfg = normalize_config(cfg.clone());
        clean_cfg.active_workspace = ws_id.clone();

        let ws = WorkspaceProfile {
            id: ws_id,
            name: clean_name.to_string(),
            description: description.trim().to_string(),
            updated_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            config: clean_cfg,
            accounts: accounts.iter().map(WorkspaceAccountState::from).collect(),
        };
        let json_str = serde_json::to_string_pretty(&ws).map_err(|e| e.to_string())? + "\n";
        fs::write(&path, json_str).map_err(|e| e.to_string())?;
        Ok(ws)
    }

    pub fn save_raw_workspace(&self, mut ws: WorkspaceProfile) -> Result<WorkspaceProfile, String> {
        if ws.id.trim().is_empty() {
            ws.id = sanitize_workspace_id(&ws.name);
        }
        if ws.name.trim().is_empty() {
            ws.name = ws.id.clone();
        }
        ws.config = normalize_config(ws.config);
        let path = self.workspace_path(&ws.id)?;
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let json_str = serde_json::to_string_pretty(&ws).map_err(|e| e.to_string())? + "\n";
        fs::write(&path, json_str).map_err(|e| e.to_string())?;
        Ok(ws)
    }

    pub fn load_workspace(&self, id: &str) -> Result<WorkspaceProfile, String> {
        let path = self.workspace_path(id)?;
        let raw = fs::read_to_string(&path).map_err(|e| format!("Failed reading workspace: {e}"))?;
        let mut ws: WorkspaceProfile =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid workspace JSON: {e}"))?;
        ws.config = normalize_config(ws.config);
        Ok(ws)
    }

    pub fn delete_workspace(&self, id: &str) -> Result<(), String> {
        let path = self.workspace_path(id)?;
        if path.exists() {
            fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn apply_workspace_to_accounts(
        ws: &WorkspaceProfile,
        current: &[AccountProfile],
    ) -> Vec<AccountProfile> {
        let mut updated = current.to_vec();
        for acc in &mut updated {
            if let Some(state) = ws.accounts.iter().find(|s| s.account_id == acc.account_id) {
                acc.enabled = state.enabled;
                acc.game_preset_id = state.game_preset_id.clone();
                acc.place_id = state.place_id.clone();
                acc.private_server_url = state.private_server_url.clone();
                acc.join_mode = state.join_mode.clone();
                acc.job_id = state.job_id.clone();
                acc.group_tag = state.group_tag.clone();
                acc.window_slot = state.window_slot;
                acc.window_rect = state.window_rect.clone();
                acc.disconnect_grace_sec = state.disconnect_grace_sec;
                acc.teleport_grace_sec = state.teleport_grace_sec;
                acc.relaunch_cooldown_sec = state.relaunch_cooldown_sec;
                acc.join_timeout_sec = state.join_timeout_sec;
                acc.max_retries = state.max_retries;
                acc.periodic_restart_min = state.periodic_restart_min;
                acc.normalize();
            }
        }
        updated
    }
}
