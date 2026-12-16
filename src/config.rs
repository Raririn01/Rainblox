use std::collections::HashSet;
use std::fs;
use std::path::Path;

use rand::Rng;
use regex::Regex;
use serde::{Deserialize, Serialize};
use url::Url;

pub const DEFAULT_PLACE_ID: &str = "8304191830";
pub const DEFAULT_UNIVERSE_ID: &str = "3183403065";
pub const DEFAULT_GAME_NAME: &str = "Anime Adventures";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DiscordAlertRules {
    pub notify_on_join_success: bool,
    pub notify_on_rejoin: bool,
    pub notify_on_rejoin_threshold: bool,
    pub rejoin_threshold_count: u32,
    pub notify_on_fatal_error: bool,
    pub notify_on_safe_mode_limit: bool,
}

impl Default for DiscordAlertRules {
    fn default() -> Self {
        Self {
            notify_on_join_success: false,
            notify_on_rejoin: true,
            notify_on_rejoin_threshold: true,
            rejoin_threshold_count: 3,
            notify_on_fatal_error: true,
            notify_on_safe_mode_limit: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GamePreset {
    pub preset_id: String,
    pub name: String,
    pub place_id: String,
    pub universe_id: String,
    pub icon_url: String,
    pub private_server_url: String,
}

impl Default for GamePreset {
    fn default() -> Self {
        Self {
            preset_id: "preset_aa".to_string(),
            name: DEFAULT_GAME_NAME.to_string(),
            place_id: DEFAULT_PLACE_ID.to_string(),
            universe_id: DEFAULT_UNIVERSE_ID.to_string(),
            icon_url: String::new(),
            private_server_url: String::new(),
        }
    }
}

pub fn default_game_presets() -> Vec<GamePreset> {
    vec![GamePreset::default()]
}

fn default_true() -> bool {
    true
}
fn default_place() -> String {
    DEFAULT_PLACE_ID.to_string()
}
fn default_universe() -> String {
    DEFAULT_UNIVERSE_ID.to_string()
}
fn default_game_name() -> String {
    DEFAULT_GAME_NAME.to_string()
}
fn default_check_interval() -> u64 {
    3
}
fn default_disc_grace() -> u64 {
    12
}
fn default_tp_grace() -> u64 {
    25
}
fn default_tray_grace() -> u64 {
    6
}
fn default_join_timeout() -> u64 {
    70
}
fn default_load_timeout() -> u64 {
    65
}
fn default_load_stall_grace() -> u64 {
    35
}
fn default_cooldown() -> u64 {
    45
}
fn default_stagger() -> u64 {
    8
}
fn default_language() -> String {
    "th".to_string()
}
fn default_density() -> String {
    "card".to_string()
}
fn default_theme() -> String {
    "emerald".to_string()
}
fn default_layout_mode() -> String {
    "grid".to_string()
}
fn default_win_w() -> i32 {
    800
}
fn default_win_h() -> i32 {
    600
}
fn default_freeze_grace() -> u64 {
    20
}
fn default_fps_cap() -> u32 {
    60
}
fn default_window_gap() -> i32 {
    0
}
fn default_eco_cpu_mode() -> String {
    "off".to_string()
}
fn default_ram_trim_interval() -> u64 {
    60
}
fn default_safe_max_concurrent() -> usize {
    4
}
fn default_safe_min_free_ram_mb() -> u64 {
    2048
}
fn default_safe_est_ram_per_account_mb() -> u64 {
    700
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    #[serde(default = "default_game_name")]
    pub game_name: String,
    #[serde(default = "default_place")]
    pub place_id: String,
    #[serde(default = "default_universe")]
    pub universe_id: String,
    pub private_server_url: String,
    #[serde(default = "default_check_interval")]
    pub check_interval_sec: u64,
    #[serde(default = "default_disc_grace")]
    pub disconnect_grace_sec: u64,
    #[serde(default = "default_tp_grace")]
    pub teleport_grace_sec: u64,
    #[serde(default = "default_tray_grace")]
    pub tray_grace_sec: u64,
    #[serde(default = "default_join_timeout")]
    pub join_timeout_sec: u64,
    #[serde(default = "default_load_timeout")]
    pub load_timeout_sec: u64,
    #[serde(default = "default_load_stall_grace")]
    pub load_stall_grace_sec: u64,
    #[serde(default = "default_cooldown")]
    pub relaunch_cooldown_sec: u64,
    #[serde(default = "default_freeze_grace")]
    pub freeze_grace_sec: u64,
    #[serde(default = "default_true")]
    pub require_internet: bool,
    pub auto_start_watchdog: bool,
    #[serde(default = "default_stagger")]
    pub launch_stagger_sec: u64,
    #[serde(default = "default_true")]
    pub enable_multi_instance: bool,
    pub auto_tile_windows: bool,
    pub setup_completed: bool,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_density")]
    pub view_density: String,
    #[serde(default = "default_theme")]
    pub accent_theme: String,
    #[serde(default = "default_layout_mode")]
    pub window_layout_mode: String,
    #[serde(default = "default_win_w")]
    pub window_width: i32,
    #[serde(default = "default_win_h")]
    pub window_height: i32,
    pub window_monitor: usize,
    #[serde(default = "default_window_gap")]
    pub window_gap_px: i32,
    #[serde(default = "default_fps_cap")]
    pub fps_cap: u32,
    #[serde(default)]
    pub low_graphics_mode: bool,
    #[serde(default)]
    pub potato_textures: bool,
    #[serde(default)]
    pub potato_xml_settings: bool,
    #[serde(default = "default_eco_cpu_mode")]
    pub eco_cpu_mode: String,
    #[serde(default)]
    pub ram_trim_enabled: bool,
    #[serde(default = "default_ram_trim_interval")]
    pub ram_trim_interval_sec: u64,
    pub discord_webhook_url: String,
    #[serde(default)]
    pub discord_alerts: DiscordAlertRules,
    #[serde(default = "default_true")]
    pub safe_mode_enabled: bool,
    #[serde(default = "default_safe_max_concurrent")]
    pub safe_mode_max_concurrent: usize,
    #[serde(default = "default_safe_min_free_ram_mb")]
    pub safe_mode_min_free_ram_mb: u64,
    #[serde(default = "default_safe_est_ram_per_account_mb")]
    pub safe_mode_est_ram_per_account_mb: u64,
    #[serde(default)]
    pub active_workspace: String,
    #[serde(default)]
    pub last_seen_version: String,
    #[serde(default = "default_game_presets")]
    pub game_presets: Vec<GamePreset>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            game_name: DEFAULT_GAME_NAME.to_string(),
            place_id: DEFAULT_PLACE_ID.to_string(),
            universe_id: DEFAULT_UNIVERSE_ID.to_string(),
            private_server_url: String::new(),
            check_interval_sec: 3,
            disconnect_grace_sec: 12,
            teleport_grace_sec: 25,
            tray_grace_sec: 6,
            join_timeout_sec: 70,
            load_timeout_sec: 65,
            load_stall_grace_sec: 35,
            relaunch_cooldown_sec: 45,
            freeze_grace_sec: 20,
            require_internet: true,
            auto_start_watchdog: false,
            launch_stagger_sec: 8,
            enable_multi_instance: true,
            auto_tile_windows: false,
            setup_completed: false,
            language: "th".to_string(),
            view_density: "card".to_string(),
            accent_theme: "emerald".to_string(),
            window_layout_mode: "grid".to_string(),
            window_width: 800,
            window_height: 600,
            window_monitor: 0,
            window_gap_px: 0,
            fps_cap: 60,
            low_graphics_mode: false,
            potato_textures: false,
            potato_xml_settings: false,
            eco_cpu_mode: "off".to_string(),
            ram_trim_enabled: false,
            ram_trim_interval_sec: 60,
            discord_webhook_url: String::new(),
            discord_alerts: DiscordAlertRules::default(),
            safe_mode_enabled: true,
            safe_mode_max_concurrent: 4,
            safe_mode_min_free_ram_mb: 2048,
            safe_mode_est_ram_per_account_mb: 700,
            active_workspace: String::new(),
            last_seen_version: String::new(),
            game_presets: default_game_presets(),
        }
    }
}

pub fn normalize_game_presets(raw: Vec<GamePreset>) -> Vec<GamePreset> {
    let mut cleaned = Vec::new();
    let mut seen_ids = HashSet::new();
    for (idx, row) in raw.into_iter().enumerate() {
        let pid = row.place_id.trim().to_string();
        if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let mut preset_id = if row.preset_id.trim().is_empty() {
            format!("preset_{pid}_{idx}")
        } else {
            row.preset_id.trim().to_string()
        };
        if seen_ids.contains(&preset_id) {
            preset_id = format!("{preset_id}_{idx}");
        }
        seen_ids.insert(preset_id.clone());
        let name = if row.name.trim().is_empty() {
            format!("Place {pid}")
        } else {
            row.name.trim().to_string()
        };
        cleaned.push(GamePreset {
            preset_id,
            name,
            place_id: pid,
            universe_id: row.universe_id.trim().to_string(),
            icon_url: row.icon_url.trim().to_string(),
            private_server_url: row.private_server_url.trim().to_string(),
        });
    }
    if cleaned.is_empty() {
        default_game_presets()
    } else {
        cleaned
    }
}

pub fn normalize_config(mut cfg: AppConfig) -> AppConfig {
    let pid = cfg.place_id.trim().to_string();
    cfg.place_id = if pid.is_empty() {
        DEFAULT_PLACE_ID.to_string()
    } else {
        pid
    };
    let uid = cfg.universe_id.trim().to_string();
    cfg.universe_id = if uid.is_empty() {
        DEFAULT_UNIVERSE_ID.to_string()
    } else {
        uid
    };
    cfg.private_server_url = cfg.private_server_url.trim().to_string();
    cfg.discord_webhook_url = cfg.discord_webhook_url.trim().to_string();
    if cfg.language != "th" && cfg.language != "en" {
        cfg.language = "th".to_string();
    }
    if !matches!(cfg.view_density.as_str(), "card" | "compact" | "list") {
        cfg.view_density = "card".to_string();
    }
    if !matches!(
        cfg.accent_theme.as_str(),
        "emerald" | "violet" | "sky" | "amber" | "mono"
    ) {
        cfg.accent_theme = "emerald".to_string();
    }
    if !matches!(
        cfg.window_layout_mode.as_str(),
        "split_50_50"
            | "split_65_35"
            | "left_main_2_right"
            | "grid_2x2"
            | "cols_3"
            | "grid"
            | "custom_size"
    ) {
        cfg.window_layout_mode = "grid".to_string();
    }
    cfg.tray_grace_sec = cfg.tray_grace_sec.clamp(1, 300);
    cfg.join_timeout_sec = cfg.join_timeout_sec.clamp(15, 1800);
    cfg.load_timeout_sec = if cfg.load_timeout_sec == 0 {
        0
    } else {
        cfg.load_timeout_sec.clamp(15, 1800)
    };
    cfg.load_stall_grace_sec = if cfg.load_stall_grace_sec == 0 {
        0
    } else {
        cfg.load_stall_grace_sec.clamp(5, 1800)
    };
    cfg.freeze_grace_sec = cfg.freeze_grace_sec.min(600);
    cfg.window_width = cfg.window_width.clamp(320, 7680);
    cfg.window_height = cfg.window_height.clamp(240, 4320);
    cfg.window_gap_px = cfg.window_gap_px.clamp(0, 48);
    cfg.fps_cap = if cfg.fps_cap == 0 {
        0
    } else {
        cfg.fps_cap.clamp(10, 240)
    };
    if !matches!(cfg.eco_cpu_mode.as_str(), "off" | "below_normal" | "eco") {
        cfg.eco_cpu_mode = "off".to_string();
    }
    cfg.ram_trim_interval_sec = cfg.ram_trim_interval_sec.clamp(15, 600);
    cfg.discord_alerts.rejoin_threshold_count =
        cfg.discord_alerts.rejoin_threshold_count.clamp(1, 100);
    cfg.safe_mode_max_concurrent = cfg.safe_mode_max_concurrent.clamp(1, 32);
    cfg.safe_mode_min_free_ram_mb = cfg.safe_mode_min_free_ram_mb.clamp(256, 65536);
    cfg.safe_mode_est_ram_per_account_mb =
        cfg.safe_mode_est_ram_per_account_mb.clamp(150, 4096);
    cfg.active_workspace = cfg.active_workspace.trim().to_string();
    cfg.last_seen_version = cfg.last_seen_version.trim().to_string();
    cfg.game_presets = normalize_game_presets(cfg.game_presets);
    cfg
}

pub fn load_config(path: &Path) -> AppConfig {
    if !path.exists() {
        return normalize_config(AppConfig::default());
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return normalize_config(AppConfig::default());
    };
    let parsed: AppConfig = serde_json::from_str(&raw).unwrap_or_default();
    normalize_config(parsed)
}

pub fn save_config(path: &Path, cfg: &AppConfig) -> Result<AppConfig, String> {
    let merged = normalize_config(cfg.clone());
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let serialized = serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())? + "\n";
    fs::write(path, serialized).map_err(|e| e.to_string())?;
    Ok(merged)
}

pub fn export_config_json(cfg: &AppConfig) -> Result<String, String> {
    let payload = serde_json::json!({
        "rainblox_export": true,
        "version": 2,
        "config": normalize_config(cfg.clone()),
    });
    serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())
}

pub fn import_config_json(raw: &str) -> Result<AppConfig, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("Invalid JSON: {e}"))?;
    let target = if let Some(inner) = val.get("config") {
        inner.clone()
    } else {
        val
    };
    let parsed: AppConfig =
        serde_json::from_value(target).map_err(|e| format!("Invalid config format: {e}"))?;
    Ok(normalize_config(parsed))
}

pub fn extract_private_server_code(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return String::new();
    }
    let lower = text.to_ascii_lowercase();
    if text.contains("://") || lower.contains("roblox.com") || lower.contains("code=") {
        let candidate = if text.contains("://") {
            text.to_string()
        } else {
            format!("https://{text}")
        };
        if let Ok(parsed) = Url::parse(&candidate) {
            for key in ["privateServerLinkCode", "linkCode", "code"] {
                for (k, v) in parsed.query_pairs() {
                    if k == key && !v.trim().is_empty() {
                        return v.trim().to_string();
                    }
                }
            }
        }
    }
    let re = Regex::new(r"^[A-Za-z0-9_-]{8,}$").expect("valid regex");
    if re.is_match(text) {
        text.to_string()
    } else {
        String::new()
    }
}

pub fn parse_target_override(raw: &str, fallback_place_id: &str) -> Result<(String, String), String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok((fallback_place_id.to_string(), String::new()));
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        return Ok((text.to_string(), String::new()));
    }
    let re_games = Regex::new(r"(?i)roblox\.com/(?:[a-z]{2}/)?games/(\d+)").expect("valid regex");
    if let Some(caps) = re_games.captures(text) {
        let pid = caps.get(1).map(|m| m.as_str()).unwrap_or(fallback_place_id);
        let code = extract_private_server_code(text);
        if code.is_empty() {
            return Ok((pid.to_string(), String::new()));
        } else {
            return Ok((pid.to_string(), text.to_string()));
        }
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("/share") && lower.contains("code=") && !extract_private_server_code(text).is_empty() {
        return Ok((fallback_place_id.to_string(), text.to_string()));
    }
    if !extract_private_server_code(text).is_empty() {
        return Ok((fallback_place_id.to_string(), text.to_string()));
    }
    Err(format!(
        "Invalid target override '{raw}': enter a Place ID, Roblox URL, or Private Server code"
    ))
}

pub fn build_launch_uri(place_id: &str, private_server_url: &str) -> Result<String, String> {
    let pid = place_id.trim();
    if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("Invalid place_id '{place_id}': must contain digits only"));
    }
    let ps_raw = private_server_url.trim();
    if ps_raw.is_empty() {
        return Ok(format!("roblox://experiences/start?placeId={pid}"));
    }
    let lower = ps_raw.to_ascii_lowercase();
    if lower.contains("/share") && lower.contains("code=") {
        let candidate = if ps_raw.contains("://") {
            ps_raw.to_string()
        } else {
            format!("https://{ps_raw}")
        };
        if let Ok(parsed) = Url::parse(&candidate) {
            let mut code = String::new();
            let mut share_type = "Server".to_string();
            for (k, v) in parsed.query_pairs() {
                if k == "code" && !v.trim().is_empty() {
                    code = v.trim().to_string();
                } else if k == "type" && !v.trim().is_empty() {
                    share_type = v.trim().to_string();
                }
            }
            if !code.is_empty() {
                return Ok(format!(
                    "roblox://navigation/share_links?code={code}&type={share_type}"
                ));
            }
        }
    }
    let code = extract_private_server_code(ps_raw);
    if code.is_empty() {
        return Err(format!(
            "Invalid private_server_url '{private_server_url}': no link code found"
        ));
    }
    Ok(format!(
        "roblox://experiences/start?placeId={pid}&linkCode={code}"
    ))
}

pub fn generate_browser_tracker_id() -> String {
    let mut rng = rand::thread_rng();
    let val: u64 = rng.gen_range(1_000_000_000_000..10_000_000_000_000);
    val.to_string()
}

pub fn build_player_protocol_uri(
    place_id: &str,
    auth_ticket: &str,
    private_server_url: &str,
    browser_tracker_id: Option<&str>,
    resolved_link_code: &str,
    job_id: &str,
    launch_time_ms: Option<u64>,
) -> Result<(String, String), String> {
    let pid = place_id.trim();
    if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("Invalid place_id '{place_id}': must contain digits only"));
    }
    if auth_ticket.trim().is_empty() {
        return Err("auth_ticket must not be empty".to_string());
    }
    let btid = match browser_tracker_id {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => generate_browser_tracker_id(),
    };
    let lt = launch_time_ms.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    });

    let link_code = if !resolved_link_code.trim().is_empty() {
        resolved_link_code.trim().to_string()
    } else {
        extract_private_server_code(private_server_url)
    };

    let place_launcher = if !link_code.is_empty() {
        format!(
            "https://assetgame.roblox.com/game/PlaceLauncher.ashx?request=RequestPrivateGame&browserTrackerId={btid}&placeId={pid}&linkCode={link_code}"
        )
    } else if !job_id.trim().is_empty() {
        format!(
            "https://assetgame.roblox.com/game/PlaceLauncher.ashx?request=RequestGameJob&browserTrackerId={btid}&placeId={pid}&gameId={}",
            job_id.trim()
        )
    } else {
        format!(
            "https://assetgame.roblox.com/game/PlaceLauncher.ashx?request=RequestGame&browserTrackerId={btid}&placeId={pid}&isPlayTogetherGame=false"
        )
    };

    let encoded_pl = url::form_urlencoded::byte_serialize(place_launcher.as_bytes()).collect::<String>();
    let uri = format!(
        "roblox-player:1+launchmode:play+gameinfo:{auth_ticket}+launchtime:{lt}+placelauncherurl:{encoded_pl}+browsertrackerid:{btid}+robloxLocale:en_us+gameLocale:en_us+channel:+LaunchExp:InApp"
    );
    Ok((uri, btid))
}

pub fn redact_launch_uri(uri: &str) -> String {
    if uri.is_empty() {
        return String::new();
    }
    let re = Regex::new(r"gameinfo:[^+]+").expect("valid regex");
    re.replace_all(uri, "gameinfo:<REDACTED>").into_owned()
}
