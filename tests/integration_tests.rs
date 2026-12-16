use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use rainblox::accounts::{normalize_cookie, AccountProfile, AccountStore, AccountWindowRect};
use rainblox::backup::{
    export_encrypted_backup_dpapi, export_encrypted_backup_password, import_encrypted_backup_dpapi,
    import_encrypted_backup_password, validate_backup_bundle, validate_config_safety,
    validate_raw_import_file, BackupBundle, SafetyLevel,
};
use rainblox::config::{
    build_launch_uri, build_player_protocol_uri, export_config_json, extract_private_server_code,
    import_config_json, load_config, parse_target_override, redact_launch_uri, save_config,
    AppConfig, DiscordAlertRules, GamePreset,
};
use rainblox::diagnostics::{
    build_redacted_feedback_bundle, redact_sensitive_text, run_diagnostics,
};
use rainblox::log_parser::{scan_roblox_log_metadata, LogStateParser};
use rainblox::roblox_api::{send_discord_webhook, ApiBases, RobloxApiError, RobloxAuthClient};
use rainblox::telemetry::{
    advice_for_status, append_history_event, build_daily_report, compute_health_score,
    compute_join_success_rate, evaluate_safe_mode_launch, export_daily_report_csv,
    export_daily_report_json, list_history_dates, load_history_events, HistoryEvent,
};
use rainblox::watchdog::{WatchdogEngine, WatchdogHooks};
use rainblox::win32::{
    clear_roblox_shared_cookies, protect_secret, unprotect_secret, MultiInstanceGuard,
    SystemResourceInfo,
};
use rainblox::workspaces::{sanitize_workspace_id, WorkspaceManager};

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&p).expect("mkdir temp");
        Self { path: p }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn test_dpapi_roundtrip_and_account_store_no_plaintext() {
    let dir = TempDir::new("rbx_dpapi");
    let acc_path = dir.path.join("accounts.json");
    let store = AccountStore::new(&acc_path);

    let secret = "_|WARNING:-DO-NOT-SHARE-THIS.|_RUST_DPAPI_SECRET_12345";
    let enc = store
        .encrypt_cookie(&format!("  Cookie: .ROBLOSECURITY={secret}; Path=/; HttpOnly "))
        .expect("encrypt cookie");
    assert!(enc.starts_with("dpapi:"));

    let mut prof = AccountProfile {
        account_id: "acc1".to_string(),
        alias: "Main".to_string(),
        username: "PlayerOne".to_string(),
        user_id: "123456".to_string(),
        encrypted_cookie: enc,
        ..Default::default()
    };
    prof.group_tag = "TeamA".to_string();
    store.upsert(prof.clone()).expect("upsert");

    let raw_disk = fs::read_to_string(&acc_path).expect("read accounts.json");
    assert!(!raw_disk.contains(secret), "plaintext cookie must never hit disk");

    let loaded = store.load();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].group_tag, "TeamA");
    let dec = store.decrypt_cookie(&loaded[0]).expect("decrypt");
    assert_eq!(dec, secret);

    let p2 = protect_secret("hello_utf8_ไทย").expect("protect");
    assert_eq!(unprotect_secret(&p2).expect("unprotect"), "hello_utf8_ไทย");
}

#[test]
fn test_config_uris_redaction_and_export_import() {
    let dir = TempDir::new("rbx_cfg");
    let cfg_path = dir.path.join("config.json");
    let mut cfg = AppConfig::default();
    cfg.language = "en".to_string();
    cfg.accent_theme = "violet".to_string();
    cfg.view_density = "compact".to_string();
    cfg.game_presets.push(GamePreset {
        preset_id: "preset_bf".to_string(),
        name: "Blox Fruits".to_string(),
        place_id: "2753915549".to_string(),
        universe_id: "994732206".to_string(),
        icon_url: String::new(),
        private_server_url: String::new(),
    });
    let saved = save_config(&cfg_path, &cfg).expect("save");
    let reloaded = load_config(&cfg_path);
    assert_eq!(reloaded.language, "en");
    assert_eq!(reloaded.game_presets.len(), 2);

    let exported = export_config_json(&saved).expect("export");
    let imported = import_config_json(&exported).expect("import");
    assert_eq!(imported.accent_theme, "violet");

    assert_eq!(
        extract_private_server_code("https://www.roblox.com/games/8304191830/AA?privateServerLinkCode=ABCDEF12345"),
        "ABCDEF12345"
    );
    assert_eq!(
        build_launch_uri("8304191830", "").expect("public"),
        "roblox://experiences/start?placeId=8304191830"
    );
    assert_eq!(
        parse_target_override("2753915549", "8304191830").expect("pid"),
        ("2753915549".to_string(), String::new())
    );

    let (u_pub, b1) =
        build_player_protocol_uri("2753915549", "SECRET_TKT", "", Some("1112223334445"), "", "", Some(1000))
            .expect("pub uri");
    assert!(u_pub.contains("gameinfo:SECRET_TKT"));
    assert!(u_pub.contains("browsertrackerid:1112223334445"));
    assert!(!redact_launch_uri(&u_pub).contains("SECRET_TKT"));
    assert_eq!(b1, "1112223334445");

    let (u_job, _) = build_player_protocol_uri(
        "9999999",
        "TKT",
        "",
        Some("1112223334445"),
        "",
        "job-uuid-abc",
        Some(1000),
    )
    .expect("job uri");
    assert!(u_job.contains("RequestGameJob"));
    assert!(u_job.contains("job-uuid-abc"));

    assert_eq!(
        normalize_cookie(" .ROBLOSECURITY=_|WARNING:-DO-NOT-SHARE-THIS.|_XYZ; Path=/ "),
        "_|WARNING:-DO-NOT-SHARE-THIS.|_XYZ"
    );
}

#[test]
fn test_multi_instance_guard_acquire_shared_release() {
    let mname = format!("Local\\RAINBLOX_TEST_{}", uuid::Uuid::new_v4().simple());
    let g1 = MultiInstanceGuard::new(Some(vec![mname.clone()]));
    let (st1, _) = g1.acquire();
    assert_eq!(st1, "ACTIVE");

    let g2 = MultiInstanceGuard::new(Some(vec![mname]));
    let (st2, _) = g2.acquire();
    assert!(st2 == "SHARED" || st2 == "ACTIVE");

    g2.release();
    g1.release();
    assert_eq!(g1.status().0, "DISABLED");
}

#[test]
fn test_log_parser_teleport_273_conflict_and_uid_extraction() {
    let dir = TempDir::new("rbx_log");
    let log_file = dir.path.join("0.749.0_20261210T120000Z_Player_ABCD_last.log");
    fs::write(
        &log_file,
        "[FLog::LogWin32BTId] Native => Engine rbxuid=9999999\n\
         [FLog::LogWin32BTId] websiteBTId is 1234567890123\n\
         [FLog::LogWin32BTId] Engine => Native set RBXEventTrackerV2 as CreateDate=1&rbxuid=1222580425&browserid=1\n",
    )
    .expect("write log");
    let meta = scan_roblox_log_metadata(&log_file);
    assert_eq!(meta.btid, "1234567890123");
    assert_eq!(meta.rbxuid, "1222580425");

    let mut parser = LogStateParser::new(0.0);
    parser.feed_line("[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000", 1.0);
    assert_eq!(parser.info.state, "IN_GAME");
    parser.feed_line("UgcExperienceController: doTeleport", 2.0);
    assert_eq!(parser.info.state, "TELEPORTING");
    // Normal server swap during teleport stays TELEPORTING
    parser.feed_line("[DFLog::NetworkClient] Client:Disconnect", 2.5);
    assert_eq!(parser.info.state, "TELEPORTING");
    // Error 273/276 must break out of TELEPORTING immediately
    parser.feed_line(
        "Client has been disconnected with reason: This game has been disconnected because you have joined a game from another device",
        3.0,
    );
    assert_eq!(parser.info.state, "DISCONNECTED");
    assert!(parser.info.same_account_conflict);

    let mut p2 = LogStateParser::new(0.0);
    p2.feed_line("[FLog::Network] Disconnect reason received: 276", 1.0);
    assert_eq!(p2.info.state, "DISCONNECTED");
    assert!(p2.info.same_account_conflict);
}

#[test]
fn test_roblox_auth_client_csrf_retry_quick_login_and_webhook() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock http");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://{addr}");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(std::time::Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let mut raw = Vec::new();
            let mut buf = [0u8; 2048];
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&raw);
            let first_line = req.lines().next().unwrap_or("");
            let has_csrf = req.to_ascii_lowercase().contains("x-csrf-token: csrf-ok");

            let resp = if first_line.contains("/v1/authentication-ticket") && !has_csrf {
                "HTTP/1.1 403 Forbidden\r\nx-csrf-token: csrf-ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            } else if first_line.contains("/v1/authentication-ticket") {
                "HTTP/1.1 200 OK\r\nrbx-authentication-ticket: MOCK_TICKET_999\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            } else if first_line.contains("/v1/users/authenticated") {
                let body = r#"{"id":1222580425,"name":"rainza2020","displayName":"raririn"}"#;
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body)
            } else if first_line.contains("/v2/login") {
                let body = r#"{"user":{"id":1222580425,"name":"rainza2020","displayName":"raririn"}}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nSet-Cookie: GuestData=UserID=1; Path=/\r\nSet-Cookie: .ROBLOSECURITY=QL_COOKIE_XYZ; Path=/; HttpOnly\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else if first_line.contains("/universes/v1/places/2753915549/universe") {
                let body = r#"{"universeId":994732206}"#;
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body)
            } else if first_line.contains("/v1/games?universeIds=994732206") {
                let body = r#"{"data":[{"name":"Blox Fruits"}]}"#;
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body)
            } else {
                let body = r#"{"data":[]}"#;
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body)
            };
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let client = RobloxAuthClient::with_bases(ApiBases {
        apis: base.clone(),
        auth: base.clone(),
        users: base.clone(),
        games: base.clone(),
        thumbs: base,
    });

    let ticket = client.fetch_auth_ticket("my_cookie").expect("ticket");
    assert_eq!(ticket, "MOCK_TICKET_999");

    let user = client.fetch_authenticated_user("my_cookie").expect("user");
    assert_eq!(user.id, "1222580425");
    assert_eq!(user.name, "rainza2020");

    let (ql_cookie, ql_user) = client.exchange_quick_login("ABC123", "pk").expect("ql");
    assert_eq!(ql_cookie, "QL_COOKIE_XYZ");
    assert_eq!(ql_user.name, "rainza2020");

    let ginfo = client.fetch_game_info("2753915549").expect("game info");
    assert_eq!(ginfo.name, "Blox Fruits");
    assert_eq!(ginfo.universe_id, "994732206");

    assert!(send_discord_webhook("https://example.com/bad", "t", "d", 0).is_err());

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(client);
    let _ = handle.join();
}

struct FakeHooks {
    clock: Mutex<f64>,
    live_pids: Mutex<Vec<u32>>,
    launches: Mutex<Vec<(String, u32)>>,
    clears: Mutex<usize>,
    webhooks: Mutex<Vec<(String, String)>>,
    log_dir: std::path::PathBuf,
}

impl WatchdogHooks for FakeHooks {
    fn get_pids(&self) -> Vec<u32> {
        self.live_pids.lock().unwrap().clone()
    }
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32> {
        candidate_pids.to_vec()
    }
    fn get_pid_ctime(&self, _pid: u32) -> Option<f64> {
        None
    }
    fn kill_pid(&self, pid: u32) -> Result<(), String> {
        self.live_pids.lock().unwrap().retain(|&p| p != pid);
        Ok(())
    }
    fn launch_protocol(&self, uri: &str) -> Result<Option<u32>, String> {
        let mut launches = self.launches.lock().unwrap();
        let pid = 7100 + (launches.len() as u32) + 1;
        launches.push((uri.to_string(), pid));
        self.live_pids.lock().unwrap().push(pid);
        let btid = uri
            .split("browsertrackerid:")
            .nth(1)
            .and_then(|s| s.split('+').next())
            .unwrap_or("0");
        let uid = if uri.contains("TKT_a1") { "101" } else { "102" };
        let log_path = self
            .log_dir
            .join(format!("0.749.0_20261210T12000{}_Player_{pid}_last.log", launches.len()));
        fs::write(
            log_path,
            format!(
                "[FLog::LogWin32BTId] websiteBTId is {btid}\n\
                 [FLog::LogWin32BTId] Engine => Native set RBXEventTrackerV2 as rbxuid={uid}&browserid={btid}\n\
                 ! Joining game 'g' place 8304191830 at 1.2.3.4\n\
                 [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n"
            ),
        )
        .expect("write fake log");
        Ok(Some(pid))
    }
    fn check_internet(&self) -> bool {
        true
    }
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        Ok(format!("TKT_{cookie}"))
    }
    fn resolve_share_link(&self, _cookie: &str, _code: str_ref) -> (String, String) {
        (String::new(), String::new())
    }
    fn tile_windows(
        &self,
        _pids: &[u32],
        _titles: &HashMap<u32, String>,
        _pid_slots: &HashMap<u32, usize>,
        _monitor_index: usize,
        _mode: &str,
        _width: i32,
        _height: i32,
        _gap_px: i32,
    ) -> usize {
        0
    }
    fn send_webhook(&self, _url: &str, title: &str, desc: &str, _color: u32) {
        self.webhooks
            .lock()
            .unwrap()
            .push((title.to_string(), desc.to_string()));
    }
    fn clear_cookies(&self) -> bool {
        *self.clears.lock().unwrap() += 1;
        true
    }
    fn clock_mono(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn wall_clock(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn sleep(&self, _secs: f64) {}
    fn player_exe(&self) -> String {
        String::new()
    }
}

#[allow(non_camel_case_types)]
type str_ref<'a> = &'a str;

#[test]
fn test_watchdog_shared_cookie_isolation_273_fast_recovery_and_policies() {
    let dir = TempDir::new("rbx_wd");
    let cookie_file = dir.path.join("Roblox").join("LocalStorage").join("RobloxCookies.dat");
    fs::create_dir_all(cookie_file.parent().unwrap()).unwrap();
    fs::write(&cookie_file, "abc").unwrap();
    assert!(clear_roblox_shared_cookies(Some(&dir.path)));
    assert!(!cookie_file.exists());

    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let hooks = Arc::new(FakeHooks {
        clock: Mutex::new(100.0),
        live_pids: Mutex::new(Vec::new()),
        launches: Mutex::new(Vec::new()),
        clears: Mutex::new(0),
        webhooks: Mutex::new(Vec::new()),
        log_dir: log_dir.clone(),
    });

    let a1 = AccountProfile {
        account_id: "a1".to_string(),
        username: "User1".to_string(),
        user_id: "101".to_string(),
        encrypted_cookie: "e1".to_string(),
        place_id: "2753915549".to_string(),
        join_mode: "public".to_string(),
        disconnect_grace_sec: Some(20),
        relaunch_cooldown_sec: Some(10),
        max_retries: 2,
        ..Default::default()
    };
    let a2 = AccountProfile {
        account_id: "a2".to_string(),
        username: "User2".to_string(),
        user_id: "102".to_string(),
        encrypted_cookie: "e2".to_string(),
        place_id: "8304191830".to_string(),
        join_mode: "job".to_string(),
        job_id: "job-xyz".to_string(),
        ..Default::default()
    };

    let mut cfg = AppConfig::default();
    cfg.launch_stagger_sec = 0;
    let mname = format!("Local\\RAINBLOX_WD_{}", uuid::Uuid::new_v4().simple());
    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![mname])));

    let mut engine = WatchdogEngine::new(
        cfg,
        vec![a1, a2],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir.clone()),
        0.0,
    );

    // 1. Initial launch clears cookies twice and respects per-account game & join_mode
    engine.step();
    assert_eq!(*hooks.clears.lock().unwrap(), 2);
    {
        let launches = hooks.launches.lock().unwrap();
        assert_eq!(launches.len(), 2);
        assert!(launches[0].0.contains("2753915549"));
        assert!(launches[1].0.contains("RequestGameJob"));
    }

    // 2. Next step: IN_GAME (clears cookies once more after multi-account join)
    *hooks.clock.lock().unwrap() = 102.0;
    let snap = engine.step();
    assert_eq!(snap.accounts[0].status, "IN_GAME");
    assert_eq!(snap.accounts[1].status, "IN_GAME");
    assert_eq!(*hooks.clears.lock().unwrap(), 3);

    // 3. Inject 273 conflict on a1 -> fast-recovers after 10s (< 20s disc_grace!)
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(log_dir.join(&snap.accounts[0].log_file))
        .unwrap();
    writeln!(f, "[FLog::Network] Disconnect reason received: 273").unwrap();
    engine.step();
    *hooks.clock.lock().unwrap() = 112.0;
    let snap2 = engine.step();
    assert_eq!(snap2.accounts[0].status, "LAUNCHING");
    assert!(snap2.accounts[0].last_event.contains("273/276"));
    assert_eq!(snap2.accounts[1].status, "IN_GAME");

    // 4. Explicit Stop/Kill disables a2 so it stays DISABLED on subsequent steps
    engine.kill_account_now("a2").expect("kill a2");
    *hooks.clock.lock().unwrap() = 120.0;
    let snap3 = engine.step();
    assert_eq!(snap3.accounts[1].status, "DISABLED");
    assert!(!snap3.accounts[1].enabled);

    guard.release();
}

struct TimeHooks {
    clock: Mutex<f64>,
    live_pids: Mutex<Vec<u32>>,
    ctimes: Mutex<HashMap<u32, f64>>,
    launches: Mutex<Vec<(String, u32)>>,
    killed: Mutex<Vec<u32>>,
    rate_limit_next: Mutex<bool>,
    log_dir: std::path::PathBuf,
}

impl WatchdogHooks for TimeHooks {
    fn get_pids(&self) -> Vec<u32> {
        self.live_pids.lock().unwrap().clone()
    }
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32> {
        candidate_pids.to_vec()
    }
    fn get_pid_ctime(&self, pid: u32) -> Option<f64> {
        self.ctimes.lock().unwrap().get(&pid).copied()
    }
    fn kill_pid(&self, pid: u32) -> Result<(), String> {
        self.live_pids.lock().unwrap().retain(|&p| p != pid);
        self.killed.lock().unwrap().push(pid);
        Ok(())
    }
    fn launch_protocol(&self, uri: &str) -> Result<Option<u32>, String> {
        let mut launches = self.launches.lock().unwrap();
        let pid = 9000 + (launches.len() as u32) + 1;
        launches.push((uri.to_string(), pid));
        self.live_pids.lock().unwrap().push(pid);
        let now = *self.clock.lock().unwrap();
        self.ctimes.lock().unwrap().insert(pid, 1_700_000_200.0 + now);
        let btid = uri
            .split("browsertrackerid:")
            .nth(1)
            .and_then(|s| s.split('+').next())
            .unwrap_or("0");
        let log_path = self
            .log_dir
            .join(format!("0.750.0_20261210T13095{}_Player_{pid}_last.log", launches.len()));
        fs::write(
            log_path,
            format!(
                "[FLog::LogWin32BTId] websiteBTId is {btid}\n\
                 ! Joining game 'g' place 8304191830 at 1.2.3.4\n\
                 [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n"
            ),
        )
        .expect("write mock log");
        Ok(Some(pid))
    }
    fn check_internet(&self) -> bool {
        true
    }
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        let mut rl = self.rate_limit_next.lock().unwrap();
        if *rl {
            *rl = false;
            return Err(RobloxApiError::RateLimited("HTTP 429 rate limited".to_string()));
        }
        Ok(format!("TKT_{cookie}"))
    }
    fn resolve_share_link(&self, _cookie: &str, _code: str_ref) -> (String, String) {
        (String::new(), String::new())
    }
    fn tile_windows(
        &self,
        _pids: &[u32],
        _titles: &HashMap<u32, String>,
        _pid_slots: &HashMap<u32, usize>,
        _monitor_index: usize,
        _mode: &str,
        _width: i32,
        _height: i32,
        _gap_px: i32,
    ) -> usize {
        0
    }
    fn send_webhook(&self, _url: &str, _title: &str, _desc: &str, _color: u32) {}
    fn clear_cookies(&self) -> bool {
        true
    }
    fn clock_mono(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn wall_clock(&self) -> f64 {
        1_700_000_200.0 + *self.clock.lock().unwrap()
    }
    fn sleep(&self, _secs: f64) {}
    fn player_exe(&self) -> String {
        String::new()
    }
}

#[test]
fn test_reconcile_global_closest_pair_prevents_cross_account_pid_theft() {
    let dir = TempDir::new("rbx_reconcile");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    // Closed log for Agnerwinn4141 created at 13:00:48Z (diff 24s from PID 6772!)
    let ts_old = chrono::NaiveDateTime::parse_from_str("20261210T130048", "%Y%m%dT%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp() as f64;
    let ts_live = chrono::NaiveDateTime::parse_from_str("20261210T130112", "%Y%m%dT%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp() as f64;
    let _ = ts_old;

    fs::write(
        log_dir.join("0.750.0_20261210T130048Z_Player_72F81_last.log"),
        "[FLog::Output] ! Joining game 'a' place 8304191830 at 1.2.3.4\n\
         [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:8304191830, userid:11926789777, universeid:3183403065\n\
         [FLog::SingleSurfaceApp] destroy controllers\n",
    )
    .unwrap();
    fs::write(
        log_dir.join("0.750.0_20261210T130112Z_Player_F8757_last.log"),
        "[FLog::Output] ! Joining game 'b' place 8304191830 at 1.2.3.4\n\
         [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:8304191830, userid:4426499671, universeid:3183403065\n\
         [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
    )
    .unwrap();

    let mut ctimes = HashMap::new();
    ctimes.insert(6772u32, ts_live);

    let hooks = Arc::new(TimeHooks {
        clock: Mutex::new(10.0),
        live_pids: Mutex::new(vec![6772]),
        ctimes: Mutex::new(ctimes),
        launches: Mutex::new(Vec::new()),
        killed: Mutex::new(Vec::new()),
        rate_limit_next: Mutex::new(false),
        log_dir: log_dir.clone(),
    });

    // Agnerwinn4141 is slot 0 (paused or enabled) — MUST NOT steal PID 6772!
    let a1 = AccountProfile {
        account_id: "agner".to_string(),
        username: "Agnerwinn4141".to_string(),
        user_id: "11926789777".to_string(),
        encrypted_cookie: "e1".to_string(),
        enabled: true,
        ..Default::default()
    };
    let a2 = AccountProfile {
        account_id: "sweet".to_string(),
        username: "SweetZombie_5502".to_string(),
        user_id: "4426499671".to_string(),
        encrypted_cookie: "e2".to_string(),
        enabled: true,
        ..Default::default()
    };

    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![format!(
        "Local\\RAINBLOX_REC_{}",
        uuid::Uuid::new_v4().simple()
    )])));
    let mut engine = WatchdogEngine::new(
        AppConfig::default(),
        vec![a1, a2],
        hooks,
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );

    engine.set_running(true);
    let snap = engine.inspect_snapshot();
    assert_eq!(snap.accounts[0].pid, None, "Agnerwinn4141 must not steal SweetZombie_5502's PID 6772");
    assert_eq!(snap.accounts[1].pid, Some(6772), "SweetZombie_5502 must bind its own PID 6772");
    assert_eq!(snap.accounts[1].status, "IN_GAME");
    guard.release();
}

#[test]
fn test_same_account_duplicate_sweeper_kills_orphaned_273_window() {
    let dir = TempDir::new("rbx_dup");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let ts1 = chrono::NaiveDateTime::parse_from_str("20261210T130100", "%Y%m%dT%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp() as f64;
    let ts2 = chrono::NaiveDateTime::parse_from_str("20261210T130200", "%Y%m%dT%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp() as f64;

    fs::write(
        log_dir.join("0.750.0_20261210T130100Z_Player_OLD_last.log"),
        "[FLog::Output] ! Joining game 'x' place 8304191830 at 1.2.3.4\n\
         [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:8304191830, userid:4426499671, universeid:3183403065\n\
         [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
    )
    .unwrap();
    fs::write(
        log_dir.join("0.750.0_20261210T130200Z_Player_NEW_last.log"),
        "[FLog::Output] ! Joining game 'y' place 8304191830 at 1.2.3.4\n\
         [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:8304191830, userid:4426499671, universeid:3183403065\n\
         [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
    )
    .unwrap();

    let mut ctimes = HashMap::new();
    ctimes.insert(1001u32, ts1);
    ctimes.insert(1002u32, ts2);

    let hooks = Arc::new(TimeHooks {
        clock: Mutex::new(10.0),
        live_pids: Mutex::new(vec![1001, 1002]),
        ctimes: Mutex::new(ctimes),
        launches: Mutex::new(Vec::new()),
        killed: Mutex::new(Vec::new()),
        rate_limit_next: Mutex::new(false),
        log_dir: log_dir.clone(),
    });

    let acc = AccountProfile {
        account_id: "sweet".to_string(),
        username: "SweetZombie_5502".to_string(),
        user_id: "4426499671".to_string(),
        encrypted_cookie: "e1".to_string(),
        enabled: true,
        ..Default::default()
    };

    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![format!(
        "Local\\RAINBLOX_DUP_{}",
        uuid::Uuid::new_v4().simple()
    )])));
    let mut engine = WatchdogEngine::new(
        AppConfig::default(),
        vec![acc],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );

    let snap = engine.step();
    assert_eq!(snap.accounts[0].pid, Some(1002), "Must keep newest PID 1002");
    assert_eq!(*hooks.killed.lock().unwrap(), vec![1001], "Must kill older duplicate PID 1001");
    guard.release();
}

#[test]
fn test_comprehensive_roblox_error_codes_and_rate_limit() {
    // 1. Verify log parser error code classification
    let mut p = LogStateParser::new(0.0);
    p.feed_line("[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000", 1.0);
    p.feed_line("UgcExperienceController: doTeleport", 2.0);
    assert_eq!(p.info.state, "TELEPORTING");
    p.feed_line("[FLog::Network] Disconnect reason received: 285", 2.5);
    assert_eq!(p.info.state, "TELEPORTING");
    p.feed_line("[FLog::Network] TeleportFailed ErrorCode: 773", 3.0);
    assert_eq!(p.info.state, "DISCONNECTED");
    assert_eq!(p.info.disconnect_code, Some(773));

    // Error 264 / 273 / 276 fast conflict
    p.feed_line("[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000", 4.0);
    p.feed_line("Sending disconnect with reason: 264", 5.0);
    assert!(p.info.same_account_conflict);
    assert_eq!(p.info.fast_rejoin_grace_sec, Some(3.0));

    // Error 278 AFK kick
    p.feed_line("[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000", 6.0);
    p.feed_line("[FLog::Network] Disconnect reason received: 278", 7.0);
    assert_eq!(p.info.fast_rejoin_grace_sec, Some(5.0));

    // Error 280 outdated client -> fatal OUTDATED_CLIENT
    p.feed_line("ErrorPrompt ErrorCode: 280 Your version of Roblox may be out of date", 8.0);
    assert_eq!(p.info.fatal_status.as_deref(), Some("OUTDATED_CLIENT"));

    // Error 600 banned -> fatal ACCOUNT_RESTRICTED
    let mut p_ban = LogStateParser::new(0.0);
    p_ban.feed_line("[FLog::Network] Disconnect reason received: 600", 1.0);
    assert_eq!(p_ban.info.fatal_status.as_deref(), Some("ACCOUNT_RESTRICTED"));

    // Error 529 -> 60s extended backoff
    let mut p_529 = LogStateParser::new(0.0);
    p_529.feed_line("[FLog::Network] Disconnect reason received: 529", 1.0);
    assert_eq!(p_529.info.backoff_cooldown_sec, Some(60));

    // 2. Verify Watchdog auto-pauses Error 280 & backs off HTTP 429 cleanly
    let dir = TempDir::new("rbx_err");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let hooks = Arc::new(TimeHooks {
        clock: Mutex::new(100.0),
        live_pids: Mutex::new(Vec::new()),
        ctimes: Mutex::new(HashMap::new()),
        launches: Mutex::new(Vec::new()),
        killed: Mutex::new(Vec::new()),
        rate_limit_next: Mutex::new(true),
        log_dir: log_dir.clone(),
    });
    let acc = AccountProfile {
        account_id: "a_err".to_string(),
        username: "ErrUser".to_string(),
        user_id: "777".to_string(),
        encrypted_cookie: "e".to_string(),
        enabled: true,
        ..Default::default()
    };
    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![format!(
        "Local\\RAINBLOX_ERR_{}",
        uuid::Uuid::new_v4().simple()
    )])));
    let mut engine = WatchdogEngine::new(
        AppConfig::default(),
        vec![acc],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir.clone()),
        0.0,
    );

    // First step hits HTTP 429 -> RATE_LIMITED (not AUTH_ERROR, does not auto-disable)
    let snap_rl = engine.step();
    assert_eq!(snap_rl.accounts[0].status, "RATE_LIMITED");
    assert!(snap_rl.accounts[0].enabled);

    // After 65s backoff expires, launch succeeds
    *hooks.clock.lock().unwrap() = 165.0;
    let snap_ok = engine.step();
    assert_eq!(snap_ok.accounts[0].status, "LAUNCHING");
    let launches_before = hooks.launches.lock().unwrap().len();

    // Inject Error 280 -> Watchdog auto-pauses with OUTDATED_CLIENT and does NOT relaunch
    *hooks.clock.lock().unwrap() = 166.0;
    let snap_live = engine.step();
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(log_dir.join(&snap_live.accounts[0].log_file))
        .unwrap();
    writeln!(f, "[FLog::Network] Disconnect reason received: 280").unwrap();
    *hooks.clock.lock().unwrap() = 170.0;
    let snap_280 = engine.step();
    assert_eq!(snap_280.accounts[0].status, "OUTDATED_CLIENT");
    assert!(!snap_280.accounts[0].enabled);
    assert_eq!(hooks.launches.lock().unwrap().len(), launches_before);
    guard.release();
}

#[test]
fn test_snap_layout_geometry_all_modes_and_gaps() {
    use rainblox::win32::compute_snap_rects;

    let r_50 = compute_snap_rects("split_50_50", 0, 0, 1920, 1080, &[0, 1], 800, 600, 10);
    assert_eq!(r_50, vec![(0, 0, 955, 1080), (965, 0, 955, 1080)]);

    let r_65 = compute_snap_rects("split_65_35", 0, 0, 2000, 1000, &[0, 1], 800, 600, 0);
    assert_eq!(r_65, vec![(0, 0, 1300, 1000), (1300, 0, 700, 1000)]);

    let r_1_2 = compute_snap_rects("left_main_2_right", 0, 0, 1920, 1080, &[0, 1, 2], 800, 600, 0);
    assert_eq!(
        r_1_2,
        vec![(0, 0, 960, 1080), (960, 0, 960, 540), (960, 540, 960, 540)]
    );

    let r_2x2 = compute_snap_rects("grid_2x2", 100, 50, 1600, 1000, &[0, 3], 800, 600, 0);
    assert_eq!(r_2x2, vec![(100, 50, 800, 500), (900, 550, 800, 500)]);

    let r_3 = compute_snap_rects("cols_3", 0, 0, 1800, 900, &[0, 1, 2], 800, 600, 0);
    assert_eq!(r_3, vec![(0, 0, 600, 900), (600, 0, 600, 900), (1200, 0, 600, 900)]);

    let r_cust = compute_snap_rects("custom_size", 0, 0, 1920, 1080, &[0, 1], 640, 480, 10);
    assert_eq!(r_cust, vec![(0, 0, 640, 480), (650, 0, 640, 480)]);
}

#[test]
fn test_client_app_settings_fps_cap_and_low_graphics_preserves_existing() {
    use rainblox::win32::apply_roblox_client_settings;

    let dir = TempDir::new("rbx_fflags");
    let ver_dir = dir.path.join("version-deadbeef");
    let exe = ver_dir.join("RobloxPlayerBeta.exe");
    let cs_dir = ver_dir.join("ClientSettings");
    fs::create_dir_all(&cs_dir).unwrap();
    fs::write(&exe, b"stub").unwrap();
    let json_path = cs_dir.join("ClientAppSettings.json");
    fs::write(&json_path, r#"{"FFlagUserCustomFlag": 42}"#).unwrap();

    let out_path = apply_roblox_client_settings(120, true, Some(&exe)).unwrap();
    assert_eq!(out_path, json_path);
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(parsed["FFlagUserCustomFlag"], 42);
    assert_eq!(parsed["DFIntTaskSchedulerTargetFps"], 120);
    assert_eq!(parsed["FFlagDisablePostFx"], true);
    assert_eq!(parsed["FIntRenderShadowIntensity"], 0);

    apply_roblox_client_settings(0, false, Some(&exe)).unwrap();
    let cleared: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(cleared["FFlagUserCustomFlag"], 42);
    assert!(cleared.get("DFIntTaskSchedulerTargetFps").is_none());
    assert!(cleared.get("FFlagDisablePostFx").is_none());
}

struct FreezeHooks {
    clock: Mutex<f64>,
    pid_ctime: f64,
    live_pids: Mutex<Vec<u32>>,
    hung_pids: Mutex<Vec<u32>>,
    killed: Mutex<Vec<u32>>,
    launches: Mutex<Vec<u32>>,
    log_dir: std::path::PathBuf,
}

impl WatchdogHooks for FreezeHooks {
    fn get_pids(&self) -> Vec<u32> {
        self.live_pids.lock().unwrap().clone()
    }
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32> {
        candidate_pids.to_vec()
    }
    fn get_pid_ctime(&self, _pid: u32) -> Option<f64> {
        Some(self.pid_ctime)
    }
    fn kill_pid(&self, pid: u32) -> Result<(), String> {
        self.live_pids.lock().unwrap().retain(|&p| p != pid);
        self.hung_pids.lock().unwrap().retain(|&p| p != pid);
        self.killed.lock().unwrap().push(pid);
        Ok(())
    }
    fn launch_protocol(&self, uri: &str) -> Result<Option<u32>, String> {
        let mut launches = self.launches.lock().unwrap();
        let pid = 7100 + (launches.len() as u32);
        launches.push(pid);
        self.live_pids.lock().unwrap().push(pid);
        let btid = uri
            .split("browsertrackerid:")
            .nth(1)
            .and_then(|s| s.split('+').next())
            .unwrap_or("0");
        let log_path = self
            .log_dir
            .join(format!("0.750.0_20261210T14000{}_Player_{pid}_last.log", launches.len()));
        fs::write(
            log_path,
            format!(
                "[FLog::LogWin32BTId] websiteBTId is {btid}\n\
                 ! Joining game 'g' place 8304191830 at 1.2.3.4\n\
                 [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n"
            ),
        )
        .unwrap();
        Ok(Some(pid))
    }
    fn check_internet(&self) -> bool {
        true
    }
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        Ok(format!("TKT_{cookie}"))
    }
    fn resolve_share_link(&self, _cookie: &str, _code: str_ref) -> (String, String) {
        (String::new(), String::new())
    }
    fn is_pid_hung(&self, pid: u32) -> bool {
        self.hung_pids.lock().unwrap().contains(&pid)
    }
    fn tile_windows(
        &self,
        _pids: &[u32],
        _titles: &HashMap<u32, String>,
        _pid_slots: &HashMap<u32, usize>,
        _monitor_index: usize,
        _mode: &str,
        _width: i32,
        _height: i32,
        _gap_px: i32,
    ) -> usize {
        0
    }
    fn send_webhook(&self, _url: &str, _title: &str, _desc: &str, _color: u32) {}
    fn clear_cookies(&self) -> bool {
        true
    }
    fn clock_mono(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn wall_clock(&self) -> f64 {
        1_700_000_200.0 + *self.clock.lock().unwrap()
    }
    fn sleep(&self, _secs: f64) {}
    fn player_exe(&self) -> String {
        String::new()
    }
}

#[test]
fn test_freeze_guard_detects_hung_window_and_relaunches() {
    let dir = TempDir::new("rbx_freeze");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    fs::write(
        log_dir.join("0.750.0_20261210T135900Z_Player_7001_last.log"),
        "[FLog::Output] ! Joining game 'g' place 8304191830 at 1.2.3.4\n\
         [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:8304191830, userid:777888, universeid:3183403065\n\
         [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
    )
    .unwrap();

    let ts_live = chrono::NaiveDateTime::parse_from_str("20261210T135900", "%Y%m%dT%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp() as f64;
    let hooks = Arc::new(FreezeHooks {
        clock: Mutex::new(10.0),
        pid_ctime: ts_live,
        live_pids: Mutex::new(vec![7001]),
        hung_pids: Mutex::new(vec![7001]),
        killed: Mutex::new(Vec::new()),
        launches: Mutex::new(Vec::new()),
        log_dir: log_dir.clone(),
    });

    let acc = AccountProfile {
        account_id: "frz1".to_string(),
        username: "FreezeTester".to_string(),
        user_id: "777888".to_string(),
        encrypted_cookie: "e1".to_string(),
        enabled: true,
        ..Default::default()
    };
    let mut cfg = AppConfig::default();
    cfg.freeze_grace_sec = 15;
    cfg.relaunch_cooldown_sec = 1;

    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![format!(
        "Local\\RbxTest_{}",
        uuid::Uuid::new_v4().simple()
    )])));
    let mut engine = WatchdogEngine::new(
        cfg,
        vec![acc],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );

    let s1 = engine.step();
    assert_eq!(s1.accounts[0].status, "FROZEN");
    assert!(hooks.killed.lock().unwrap().is_empty());

    *hooks.clock.lock().unwrap() = 24.0;
    let s2 = engine.step();
    assert_eq!(s2.accounts[0].status, "FROZEN");
    assert!(hooks.killed.lock().unwrap().is_empty());

    *hooks.clock.lock().unwrap() = 26.0;
    let s3 = engine.step();
    assert_eq!(s3.accounts[0].status, "LAUNCHING");
    assert_eq!(*hooks.killed.lock().unwrap(), vec![7001]);
    assert_eq!(hooks.launches.lock().unwrap().len(), 1);
    guard.release();
}

#[test]
fn test_single_instance_app_guard_blocks_duplicate() {
    use rainblox::win32::AppSingleInstanceGuard;

    let mutex_name = format!("Local\\RainbloxTestApp_{}", uuid::Uuid::new_v4().simple());
    let g1 = AppSingleInstanceGuard::acquire_named(&mutex_name).expect("first instance acquires");
    assert!(
        AppSingleInstanceGuard::acquire_named(&mutex_name).is_err(),
        "second instance must be blocked while first is held"
    );
    drop(g1);
    let g2 = AppSingleInstanceGuard::acquire_named(&mutex_name)
        .expect("re-acquires cleanly after first instance drops");
    drop(g2);
}

#[test]
fn test_potato_textures_backup_preserves_ui_and_restores_cleanly() {
    use rainblox::win32::{
        apply_potato_textures, is_potato_textures_active, restore_potato_textures,
    };

    let dir = TempDir::new("rbx_potato_tex");
    let ver_dir = dir.path.join("version-potato");
    let exe = ver_dir.join("RobloxPlayerBeta.exe");
    let tex_dir = ver_dir.join("PlatformContent").join("pc").join("textures");
    fs::create_dir_all(tex_dir.join("plastic")).unwrap();
    fs::create_dir_all(tex_dir.join("water")).unwrap();
    fs::create_dir_all(tex_dir.join("sky")).unwrap();
    fs::create_dir_all(tex_dir.join("ui")).unwrap();
    fs::write(&exe, b"stub").unwrap();
    fs::write(tex_dir.join("plastic").join("tile.dds"), b"p").unwrap();
    fs::write(tex_dir.join("water").join("w.dds"), b"w").unwrap();
    fs::write(tex_dir.join("sky").join("s.dds"), b"s").unwrap();
    fs::write(tex_dir.join("ui").join("btn.png"), b"u").unwrap();
    fs::write(tex_dir.join("studs.dds"), b"st").unwrap();

    assert!(!is_potato_textures_active(Some(&exe)));
    let rep = apply_potato_textures(Some(&exe)).unwrap();
    assert_eq!(rep.moved_entries, 4);
    assert_eq!(rep.skipped_locked, 0);
    assert!(is_potato_textures_active(Some(&exe)));
    assert!(tex_dir.join("ui").join("btn.png").is_file());
    assert!(!tex_dir.join("plastic").exists());
    assert!(!tex_dir.join("studs.dds").exists());

    let restored = restore_potato_textures(Some(&exe)).unwrap();
    assert_eq!(restored, 4);
    assert!(!is_potato_textures_active(Some(&exe)));
    assert!(tex_dir.join("plastic").join("tile.dds").is_file());
    assert!(tex_dir.join("studs.dds").is_file());
}

#[test]
fn test_global_basic_settings_xml_potato_and_restore() {
    use rainblox::win32::{
        apply_roblox_global_basic_settings, restore_roblox_global_basic_settings,
    };

    let dir = TempDir::new("rbx_xml");
    let xml_path = dir.path.join("GlobalBasicSettings_13.xml");
    let sample = "<roblox><Item class=\"UserGameSettings\"><Properties>\n\
                  <int name=\"GraphicsQualityLevel\">5</int>\n\
                  <token name=\"SavedQualityLevel\">0</token>\n\
                  <bool name=\"Fullscreen\">true</bool>\n\
                  <float name=\"MasterVolume\">1</float>\n\
                  </Properties></Item></roblox>";
    fs::write(&xml_path, sample).unwrap();

    apply_roblox_global_basic_settings(true, true, Some(&xml_path)).unwrap();
    let updated = fs::read_to_string(&xml_path).unwrap();
    assert!(updated.contains("<int name=\"GraphicsQualityLevel\">1</int>"));
    assert!(updated.contains("<token name=\"SavedQualityLevel\">1</token>"));
    assert!(updated.contains("<bool name=\"Fullscreen\">false</bool>"));
    assert!(updated.contains("<float name=\"MasterVolume\">0</float>"));

    restore_roblox_global_basic_settings(Some(&xml_path)).unwrap();
    let restored = fs::read_to_string(&xml_path).unwrap();
    assert!(restored.contains("<token name=\"SavedQualityLevel\">0</token>"));
    assert!(restored.contains("<float name=\"MasterVolume\">0.5</float>"));
}

#[test]
fn test_client_app_settings_potato_fflags_extended() {
    use rainblox::win32::apply_roblox_client_settings;

    let dir = TempDir::new("rbx_potato_fflags");
    let ver_dir = dir.path.join("version-potato2");
    let exe = ver_dir.join("RobloxPlayerBeta.exe");
    let cs_dir = ver_dir.join("ClientSettings");
    fs::create_dir_all(&cs_dir).unwrap();
    fs::write(&exe, b"stub").unwrap();
    let json_path = cs_dir.join("ClientAppSettings.json");
    fs::write(&json_path, r#"{"FFlagCustomUserKey": "keep"}"#).unwrap();

    apply_roblox_client_settings(15, true, Some(&exe)).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(parsed["FFlagCustomUserKey"], "keep");
    assert_eq!(parsed["DFIntTaskSchedulerTargetFps"], 15);
    assert_eq!(parsed["DFFlagDebugRenderForceTechnologyVoxel"], true);
    assert_eq!(parsed["FIntFRMMinGrassDistance"], 0);
    assert_eq!(parsed["DFIntCSGLevelOfDetailSwitchingDistance"], 0);
    assert_eq!(parsed["FFlagDebugSkyGray"], true);

    apply_roblox_client_settings(0, false, Some(&exe)).unwrap();
    let cleared: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(cleared["FFlagCustomUserKey"], "keep");
    assert!(cleared.get("DFFlagDebugRenderForceTechnologyVoxel").is_none());
    assert!(cleared.get("FFlagDebugSkyGray").is_none());
}

struct PotatoHooks {
    clock: Mutex<f64>,
    pid_ctime: f64,
    live_pids: Mutex<Vec<u32>>,
    eco_calls: Mutex<Vec<(Vec<u32>, String)>>,
    trim_calls: Mutex<Vec<Vec<u32>>>,
    tex_calls: Mutex<usize>,
}

impl WatchdogHooks for PotatoHooks {
    fn get_pids(&self) -> Vec<u32> {
        self.live_pids.lock().unwrap().clone()
    }
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32> {
        candidate_pids.to_vec()
    }
    fn get_pid_ctime(&self, _pid: u32) -> Option<f64> {
        Some(self.pid_ctime)
    }
    fn kill_pid(&self, pid: u32) -> Result<(), String> {
        self.live_pids.lock().unwrap().retain(|&p| p != pid);
        Ok(())
    }
    fn launch_protocol(&self, _uri: &str) -> Result<Option<u32>, String> {
        Ok(None)
    }
    fn check_internet(&self) -> bool {
        true
    }
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        Ok(format!("TKT_{cookie}"))
    }
    fn resolve_share_link(&self, _cookie: &str, _code: str_ref) -> (String, String) {
        (String::new(), String::new())
    }
    fn apply_eco_cpu(&self, pids: &[u32], mode: &str) -> usize {
        let len = pids.len();
        self.eco_calls
            .lock()
            .unwrap()
            .push((pids.to_vec(), mode.to_string()));
        len
    }
    fn trim_memory(&self, pids: &[u32]) -> rainblox::win32::RamTrimReport {
        self.trim_calls.lock().unwrap().push(pids.to_vec());
        rainblox::win32::RamTrimReport {
            trimmed_count: pids.len(),
            before_mb: 600,
            after_mb: 420,
            freed_mb: 180,
        }
    }
    fn ensure_potato_textures(&self) -> Result<usize, String> {
        *self.tex_calls.lock().unwrap() += 1;
        Ok(4)
    }
    fn tile_windows(
        &self,
        _pids: &[u32],
        _titles: &HashMap<u32, String>,
        _pid_slots: &HashMap<u32, usize>,
        _monitor_index: usize,
        _mode: &str,
        _width: i32,
        _height: i32,
        _gap_px: i32,
    ) -> usize {
        0
    }
    fn send_webhook(&self, _url: &str, _title: &str, _desc: &str, _color: u32) {}
    fn clear_cookies(&self) -> bool {
        true
    }
    fn clock_mono(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn wall_clock(&self) -> f64 {
        1_700_000_200.0 + *self.clock.lock().unwrap()
    }
    fn sleep(&self, _secs: f64) {}
    fn player_exe(&self) -> String {
        r"C:\Roblox\version-potato-v1\RobloxPlayerBeta.exe".to_string()
    }
}

#[test]
fn test_watchdog_auto_applies_eco_cpu_and_periodic_ram_trim() {
    let dir = TempDir::new("rbx_potato_wd");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    fs::write(
        log_dir.join("0.750.0_20261211T150000Z_Player_8101_last.log"),
        "[FLog::Output] ! Joining game 'g' place 8304191830 at 1.2.3.4\n\
         [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:8304191830, userid:888999, universeid:3183403065\n\
         [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
    )
    .unwrap();

    let ts_live = chrono::NaiveDateTime::parse_from_str("20261211T150000", "%Y%m%dT%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp() as f64;
    let hooks = Arc::new(PotatoHooks {
        clock: Mutex::new(10.0),
        pid_ctime: ts_live,
        live_pids: Mutex::new(vec![8101]),
        eco_calls: Mutex::new(Vec::new()),
        trim_calls: Mutex::new(Vec::new()),
        tex_calls: Mutex::new(0),
    });

    let acc = AccountProfile {
        account_id: "pot1".to_string(),
        username: "PotatoUser".to_string(),
        user_id: "888999".to_string(),
        encrypted_cookie: "e1".to_string(),
        enabled: true,
        ..Default::default()
    };
    let mut cfg = AppConfig::default();
    cfg.potato_textures = true;
    cfg.eco_cpu_mode = "eco".to_string();
    cfg.ram_trim_enabled = true;
    cfg.ram_trim_interval_sec = 30;

    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![format!(
        "Local\\RbxTest_{}",
        uuid::Uuid::new_v4().simple()
    )])));
    let mut engine = WatchdogEngine::new(
        cfg,
        vec![acc],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );

    let _ = engine.step();
    assert_eq!(*hooks.tex_calls.lock().unwrap(), 1);
    assert_eq!(hooks.eco_calls.lock().unwrap().len(), 1);
    assert_eq!(hooks.eco_calls.lock().unwrap()[0], (vec![8101], "eco".to_string()));
    assert!(hooks.trim_calls.lock().unwrap().is_empty());

    *hooks.clock.lock().unwrap() = 20.0;
    let _ = engine.step();
    assert_eq!(*hooks.tex_calls.lock().unwrap(), 1);
    assert_eq!(hooks.eco_calls.lock().unwrap().len(), 1);
    assert!(hooks.trim_calls.lock().unwrap().is_empty());

    *hooks.clock.lock().unwrap() = 45.0;
    let _ = engine.step();
    assert_eq!(hooks.trim_calls.lock().unwrap().len(), 1);
    assert_eq!(hooks.trim_calls.lock().unwrap()[0], vec![8101]);
    guard.release();
}

#[test]
fn test_loading_stall_grace_configurable_and_zero_disables_relaunch() {
    use rainblox::config::{normalize_config, DEFAULT_UNIVERSE_ID};
    use rainblox::log_parser::{evaluate_loading_stall, LogState};

    let mut cfg = AppConfig::default();
    assert_eq!(cfg.load_stall_grace_sec, 35);
    cfg.load_stall_grace_sec = 0;
    cfg.load_timeout_sec = 0;
    let norm_zero = normalize_config(cfg);
    assert_eq!(norm_zero.load_stall_grace_sec, 0);
    assert_eq!(norm_zero.load_timeout_sec, 0);

    let mut info = LogState::new(0.0);
    info.state = "IN_GAME".to_string();
    info.place_id = "8304191830".to_string();
    info.universe_id = DEFAULT_UNIVERSE_ID.to_string();
    info.load_stall_warning = "_MAP_CONFIG".to_string();
    info.load_stall_since = 0.0;

    // 1) stall_grace_sec = 120s (higher than load_timeout = 65s) must NOT cap to 65s
    let (reason_40, evt_40) =
        evaluate_loading_stall(&info, 40.0, 65.0, 120.0, DEFAULT_UNIVERSE_ID);
    assert!(reason_40.is_none());
    assert_eq!(
        evt_40.as_deref(),
        Some("Loading slow (_MAP_CONFIG) (40s/120s)")
    );

    let (reason_125, _) =
        evaluate_loading_stall(&info, 125.0, 65.0, 120.0, DEFAULT_UNIVERSE_ID);
    assert_eq!(
        reason_125.as_deref(),
        Some("Stuck on loading screen (_MAP_CONFIG)")
    );

    // 2) stall_grace_sec = 0 and load_timeout_sec = 0 disable relaunches even at 500s
    let (reason_off, evt_off) =
        evaluate_loading_stall(&info, 500.0, 0.0, 0.0, DEFAULT_UNIVERSE_ID);
    assert!(reason_off.is_none());
    assert_eq!(evt_off.as_deref(), Some("Loading (_MAP_CONFIG) (500s)"));

    info.load_stall_warning.clear();
    let (reason_map_off, evt_map_off) =
        evaluate_loading_stall(&info, 500.0, 0.0, 0.0, DEFAULT_UNIVERSE_ID);
    assert!(reason_map_off.is_none());
    assert_eq!(
        evt_map_off.as_deref(),
        Some("Loading map (place 8304191830) (500s)")
    );
}

struct RaceHooks {
    clock: Mutex<f64>,
    base_wall: f64,
    live_pids: Mutex<Vec<u32>>,
    ctimes: Mutex<HashMap<u32, f64>>,
    killed: Mutex<Vec<u32>>,
    launches: Mutex<Vec<(String, u32)>>,
    log_dir: std::path::PathBuf,
}

impl WatchdogHooks for RaceHooks {
    fn get_pids(&self) -> Vec<u32> {
        self.live_pids.lock().unwrap().clone()
    }
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32> {
        candidate_pids.to_vec()
    }
    fn get_pid_ctime(&self, pid: u32) -> Option<f64> {
        self.ctimes.lock().unwrap().get(&pid).copied()
    }
    fn kill_pid(&self, pid: u32) -> Result<(), String> {
        self.live_pids.lock().unwrap().retain(|&p| p != pid);
        self.killed.lock().unwrap().push(pid);
        Ok(())
    }
    fn launch_protocol(&self, uri: &str) -> Result<Option<u32>, String> {
        let mut launches = self.launches.lock().unwrap();
        let pid = 9001 + (launches.len() as u32);
        let now = *self.clock.lock().unwrap();
        launches.push((uri.to_string(), pid));
        self.live_pids.lock().unwrap().push(pid);
        self.ctimes.lock().unwrap().insert(pid, self.base_wall + now);
        // Simulate first account creating its log 13s after launch, and second account
        // having no log file written yet right when the sweeper checks.
        if pid == 9001 {
            let btid = uri
                .split("browsertrackerid:")
                .nth(1)
                .and_then(|s| s.split('+').next())
                .unwrap_or("0");
            let log_ts = self.base_wall + now + 13.0;
            let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(log_ts as i64, 0).unwrap();
            let log_name = format!(
                "0.750.0_{}_Player_RACE1_last.log",
                dt.format("%Y%m%dT%H%M%SZ")
            );
            fs::write(
                self.log_dir.join(log_name),
                format!(
                    "[FLog::LogWin32BTId] websiteBTId is {btid}\n\
                     [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:8304191830, userid:11926789777, universeid:3183403065\n\
                     [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n"
                ),
            )
            .unwrap();
        }
        Ok(Some(pid))
    }
    fn check_internet(&self) -> bool {
        true
    }
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        Ok(format!("TKT_{cookie}"))
    }
    fn resolve_share_link(&self, _cookie: &str, _code: str_ref) -> (String, String) {
        (String::new(), String::new())
    }
    fn tile_windows(
        &self,
        _pids: &[u32],
        _titles: &HashMap<u32, String>,
        _pid_slots: &HashMap<u32, usize>,
        _monitor_index: usize,
        _mode: &str,
        _width: i32,
        _height: i32,
        _gap_px: i32,
    ) -> usize {
        0
    }
    fn send_webhook(&self, _url: &str, _title: &str, _desc: &str, _color: u32) {}
    fn clear_cookies(&self) -> bool {
        true
    }
    fn clock_mono(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn wall_clock(&self) -> f64 {
        self.base_wall + *self.clock.lock().unwrap()
    }
    fn sleep(&self, _secs: f64) {}
    fn player_exe(&self) -> String {
        String::new()
    }
}

#[test]
fn test_duplicate_sweeper_never_kills_other_account_launching_pid() {
    let dir = TempDir::new("rbx_race_sweep");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let base_wall = chrono::NaiveDateTime::parse_from_str("20261211T234900", "%Y%m%dT%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp() as f64;

    let hooks = Arc::new(RaceHooks {
        clock: Mutex::new(1.0),
        base_wall,
        live_pids: Mutex::new(Vec::new()),
        ctimes: Mutex::new(HashMap::new()),
        killed: Mutex::new(Vec::new()),
        launches: Mutex::new(Vec::new()),
        log_dir: log_dir.clone(),
    });

    let a1 = AccountProfile {
        account_id: "agner".to_string(),
        username: "Agnerwinn4141".to_string(),
        user_id: "11926789777".to_string(),
        encrypted_cookie: "e1".to_string(),
        enabled: true,
        ..Default::default()
    };
    let a2 = AccountProfile {
        account_id: "sweet".to_string(),
        username: "SweetZombie_5502".to_string(),
        user_id: "4426499671".to_string(),
        encrypted_cookie: "e2".to_string(),
        enabled: true,
        ..Default::default()
    };
    let mut cfg = AppConfig::default();
    cfg.launch_stagger_sec = 14;
    cfg.relaunch_cooldown_sec = 5;

    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![format!(
        "Local\\RbxTest_{}",
        uuid::Uuid::new_v4().simple()
    )])));
    let mut engine = WatchdogEngine::new(
        cfg,
        vec![a1, a2],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );

    // Step 1: Agnerwinn4141 launches PID 9001 at t=1 (its log timestamp will be t=14)
    let _ = engine.step();
    assert_eq!(hooks.launches.lock().unwrap().len(), 1);

    // Step 2: SweetZombie_5502 launches PID 9002 at t=15 (1s after Agner's log, with no log yet)
    *hooks.clock.lock().unwrap() = 15.0;
    let _ = engine.step();
    assert_eq!(hooks.launches.lock().unwrap().len(), 2);

    // Step 3: Next step runs reconcile_bindings + sweep_duplicate_pids_for_slot on Agnerwinn4141.
    // Agnerwinn4141 MUST NOT mistake SweetZombie's PID 9002 for a duplicate of PID 9001!
    *hooks.clock.lock().unwrap() = 16.0;
    let snap3 = engine.step();
    assert!(
        hooks.killed.lock().unwrap().is_empty(),
        "sibling launching PID 9002 must never be killed by duplicate sweeper"
    );
    assert_eq!(snap3.accounts[0].pid, Some(9001));
    assert_eq!(snap3.accounts[1].pid, Some(9002));
    guard.release();
}

#[test]
fn test_log_parser_critical_settings_error_and_retry_recovery() {
    let mut parser = LogStateParser::new(0.0);

    // Normal FlagFetchingStarterModule lines must keep state UNKNOWN
    parser.feed_line(
        "2026-12-14T15:34:12.196Z,0.196353,0dc8,6,Warning [FLog::FlagFetchingStarterModule] Starting FlagFetchingStarterModule",
        1.0,
    );
    parser.feed_line(
        "2026-12-14T15:34:12.196Z,0.196353,0dc8,6,Warning [FLog::FlagFetchingStarterModule] Denied local configuration for: FFlagDisablePostFx",
        1.5,
    );
    assert_eq!(parser.info.state, "UNKNOWN");

    // Critical settings / flag fetch exceptions must mark DISCONNECTED with 3s fast rejoin
    parser.feed_line(
        "2026-12-14T15:34:18.236Z,6.236481,0dc8,6,Error [FLog::Error] fetch flag exception: HttpError: SslConnectFail",
        2.0,
    );
    assert_eq!(parser.info.state, "DISCONNECTED");
    assert_eq!(parser.info.fast_rejoin_grace_sec, Some(3.0));
    assert!(parser.info.last_reason.contains("Critical settings"));
    assert!(parser.info.last_reason.contains("SslConnectFail"));

    parser.feed_line(
        "2026-12-14T15:34:18.236Z,6.236481,0dc8,6,Error [FLog::FlagFetchingStarterModule] Failed to download or apply critical settings, please check your internet connection. Error info: HttpError: SslConnectFail",
        2.5,
    );
    assert_eq!(parser.info.state, "DISCONNECTED");
    assert_eq!(parser.info.fast_rejoin_grace_sec, Some(3.0));
    assert!(parser.info.last_event_text.contains("Critical settings"));
    assert!(parser.info.last_event_text.contains("SslConnectFail"));

    // Retry succeeding with Successfully loaded flags transitions back to JOINING
    parser.feed_line(
        "2026-12-14T15:34:25.000Z,13.000000,0dc8,6,Warning [FLog::FlagFetchingStarterModule] Successfully loaded flags",
        3.0,
    );
    assert_eq!(parser.info.state, "JOINING");
    assert_eq!(parser.info.fast_rejoin_grace_sec, None);
}

struct ErrorDialogHooks {
    clock: Mutex<f64>,
    pid_ctime: f64,
    online: Mutex<bool>,
    live_pids: Mutex<Vec<u32>>,
    dialogs: Mutex<HashMap<u32, String>>,
    crash_dialogs: Mutex<Vec<(u32, String)>>,
    dismissed_crash_calls: Mutex<usize>,
    killed: Mutex<Vec<u32>>,
    launches: Mutex<Vec<(String, u32)>>,
    log_dir: std::path::PathBuf,
}

impl WatchdogHooks for ErrorDialogHooks {
    fn get_pids(&self) -> Vec<u32> {
        self.live_pids.lock().unwrap().clone()
    }
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32> {
        // #32770 dialogs are excluded from visible game windows
        let dlgs = self.dialogs.lock().unwrap();
        candidate_pids
            .iter()
            .copied()
            .filter(|pid| !dlgs.contains_key(pid))
            .collect()
    }
    fn get_error_dialogs(&self, candidate_pids: &[u32]) -> HashMap<u32, String> {
        let dlgs = self.dialogs.lock().unwrap();
        candidate_pids
            .iter()
            .filter_map(|pid| dlgs.get(pid).map(|msg| (*pid, msg.clone())))
            .collect()
    }
    fn dismiss_crash_dialogs(&self) -> Vec<(u32, String)> {
        *self.dismissed_crash_calls.lock().unwrap() += 1;
        let mut cd = self.crash_dialogs.lock().unwrap();
        std::mem::take(&mut *cd)
    }
    fn get_pid_ctime(&self, _pid: u32) -> Option<f64> {
        Some(self.pid_ctime)
    }
    fn kill_pid(&self, pid: u32) -> Result<(), String> {
        self.live_pids.lock().unwrap().retain(|&p| p != pid);
        self.dialogs.lock().unwrap().remove(&pid);
        self.killed.lock().unwrap().push(pid);
        Ok(())
    }
    fn launch_protocol(&self, uri: &str) -> Result<Option<u32>, String> {
        let mut launches = self.launches.lock().unwrap();
        let pid = 8200 + (launches.len() as u32) + 1;
        launches.push((uri.to_string(), pid));
        self.live_pids.lock().unwrap().push(pid);
        let btid = uri
            .split("browsertrackerid:")
            .nth(1)
            .and_then(|s| s.split('+').next())
            .unwrap_or("0");
        let log_path = self.log_dir.join(format!(
            "0.750.0_20261214T15360{}_Player_{pid}_last.log",
            launches.len()
        ));
        fs::write(
            log_path,
            format!(
                "[FLog::LogWin32BTId] websiteBTId is {btid}\n\
                 ! Joining game 'g' place 8304191830 at 1.2.3.4\n\
                 [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n"
            ),
        )
        .unwrap();
        Ok(Some(pid))
    }
    fn check_internet(&self) -> bool {
        *self.online.lock().unwrap()
    }
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        Ok(format!("TKT_{cookie}"))
    }
    fn resolve_share_link(&self, _cookie: &str, _code: str_ref) -> (String, String) {
        (String::new(), String::new())
    }
    fn tile_windows(
        &self,
        _pids: &[u32],
        _titles: &HashMap<u32, String>,
        _pid_slots: &HashMap<u32, usize>,
        _monitor_index: usize,
        _mode: &str,
        _width: i32,
        _height: i32,
        _gap_px: i32,
    ) -> usize {
        0
    }
    fn send_webhook(&self, _url: &str, _title: &str, _desc: &str, _color: u32) {}
    fn clear_cookies(&self) -> bool {
        true
    }
    fn clock_mono(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn wall_clock(&self) -> f64 {
        1_700_000_200.0 + *self.clock.lock().unwrap()
    }
    fn sleep(&self, _secs: f64) {}
    fn player_exe(&self) -> String {
        String::new()
    }
}

#[test]
fn test_watchdog_error_dialog_dismisses_and_relaunches() {
    let dir = TempDir::new("rbx_err_dlg");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    fs::write(
        log_dir.join("0.750.0_20261214T153412Z_Player_8101_last.log"),
        "[FLog::Output] ! Joining game 'g' place 8304191830 at 1.2.3.4\n\
         [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:8304191830, userid:555111, universeid:3183403065\n",
    )
    .unwrap();

    let ts_live = chrono::NaiveDateTime::parse_from_str("20261214T153412", "%Y%m%dT%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp() as f64;
    let mut initial_dlgs = HashMap::new();
    initial_dlgs.insert(
        8101u32,
        "Failed to download or apply critical settings, please check your internet connection."
            .to_string(),
    );

    let hooks = Arc::new(ErrorDialogHooks {
        clock: Mutex::new(10.0),
        pid_ctime: ts_live,
        online: Mutex::new(true),
        live_pids: Mutex::new(vec![8101]),
        dialogs: Mutex::new(initial_dlgs),
        crash_dialogs: Mutex::new(vec![(9901, "Crash handler error".to_string())]),
        dismissed_crash_calls: Mutex::new(0),
        killed: Mutex::new(Vec::new()),
        launches: Mutex::new(Vec::new()),
        log_dir: log_dir.clone(),
    });

    let acc = AccountProfile {
        account_id: "dlg1".to_string(),
        username: "DialogTester".to_string(),
        user_id: "555111".to_string(),
        encrypted_cookie: "e1".to_string(),
        enabled: true,
        ..Default::default()
    };
    let mut cfg = AppConfig::default();
    cfg.relaunch_cooldown_sec = 5;
    cfg.disconnect_grace_sec = 10;

    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![format!(
        "Local\\RbxDlgTest_{}",
        uuid::Uuid::new_v4().simple()
    )])));
    let mut engine = WatchdogEngine::new(
        cfg,
        vec![acc],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );

    // Case 1: Popup appears -> ERROR_DIALOG (never TRAY_ONLY), crash dialog dismissed, then relaunched after 3s
    let s1 = engine.step();
    assert_eq!(s1.accounts[0].status, "ERROR_DIALOG");
    assert_eq!(*hooks.dismissed_crash_calls.lock().unwrap(), 1);
    assert!(hooks.killed.lock().unwrap().is_empty());

    *hooks.clock.lock().unwrap() = 14.0;
    let s2 = engine.step();
    assert_eq!(s2.accounts[0].status, "LAUNCHING");
    assert_eq!(*hooks.killed.lock().unwrap(), vec![8101]);
    assert_eq!(hooks.launches.lock().unwrap().len(), 1);
    let new_pid = s2.accounts[0].pid.expect("new pid");

    // Case 2: Error popup appears while internet is offline -> popup dismissed immediately after 3s grace,
    // status becomes OFFLINE, and relaunches with preserved Error popup reason once online
    *hooks.online.lock().unwrap() = false;
    hooks.dialogs.lock().unwrap().insert(
        new_pid,
        "Failed to download or apply critical settings, please check your internet connection."
            .to_string(),
    );
    *hooks.clock.lock().unwrap() = 20.0;
    let s3 = engine.step();
    assert_eq!(s3.accounts[0].status, "ERROR_DIALOG");

    *hooks.clock.lock().unwrap() = 24.0;
    let s4 = engine.step();
    assert_eq!(s4.accounts[0].status, "OFFLINE");
    assert_eq!(s4.accounts[0].pid, None, "stuck popup PID must be killed while offline");
    assert!(hooks.killed.lock().unwrap().contains(&new_pid));

    *hooks.online.lock().unwrap() = true;
    *hooks.clock.lock().unwrap() = 26.0;
    let s5 = engine.step();
    assert_eq!(s5.accounts[0].status, "LAUNCHING");
    assert!(s5.accounts[0].last_event.contains("Error popup:"));
    assert_eq!(hooks.launches.lock().unwrap().len(), 2);

    guard.release();
}

#[test]
fn test_log_parser_post_teleport_delayed_client_disconnect() {
    // 1a. Exact real-log sequence in same poll (`now = 10.0`), delayed Client:Disconnect +0.89s later
    let mut p_same_now = LogStateParser::new(0.0);
    let real_lines = [
        "2026-12-15T21:39:13.845Z,2.845354,4c70,6,Info [DFLog::NetworkClient] Connection accepted from 128.116.97.33|58997",
        "2026-12-15T21:39:38.641Z,27.641804,23ac,6,Info [FLog::UgcExperienceController] UgcExperienceController: doTeleport: url ",
        "2026-12-15T21:39:38.737Z,27.737513,1158,6,Info [DFLog::NetworkClient] Client:Disconnect",
        "2026-12-15T21:39:38.873Z,27.873659,2098,6 [FLog::Output] ! Joining game '60635cbc-9f04-4f13-bb85-1208d860a124' place 8304191830 at 10.32.39.159",
        "2026-12-15T21:39:39.045Z,28.045061,43b8,6,Info [DFLog::NetworkClient] Connection accepted from 128.116.46.33|53873",
        "2026-12-15T21:39:39.935Z,28.935852,2098,6,Info [DFLog::NetworkClient] Client:Disconnect",
    ];
    for line in real_lines {
        p_same_now.feed_line(line, 10.0);
    }
    assert_eq!(p_same_now.info.state, "IN_GAME");

    // 1b. Same real-log sequence across later poll (`now + 3.0`)
    let mut p_later_poll = LogStateParser::new(0.0);
    p_later_poll.feed_line(real_lines[0], 10.0);
    p_later_poll.feed_line(real_lines[1], 35.0);
    p_later_poll.feed_line(real_lines[2], 35.0);
    p_later_poll.feed_line(real_lines[3], 35.0);
    p_later_poll.feed_line(real_lines[4], 35.0);
    assert_eq!(p_later_poll.info.state, "IN_GAME");
    p_later_poll.feed_line(real_lines[5], 38.0);
    assert_eq!(p_later_poll.info.state, "IN_GAME");

    // 2. A second Client:Disconnect after the one-shot cleanup is consumed -> DISCONNECTED
    p_later_poll.feed_line(
        "2026-12-15T21:39:40.500Z,29.500000,2098,6,Info [DFLog::NetworkClient] Client:Disconnect",
        38.5,
    );
    assert_eq!(p_later_poll.info.state, "DISCONNECTED");
    assert_eq!(p_later_poll.info.last_reason, "Connection lost");

    // 3. Real disconnect lines arriving 1s after post-teleport Connection accepted -> DISCONNECTED
    for real_disc_line in [
        "2026-12-15T21:39:40.045Z,29.045061,43b8,6 [FLog::Network] Connection lost",
        "2026-12-15T21:39:40.045Z,29.045061,43b8,6 [FLog::Error] ErrorPrompt shown",
        "2026-12-15T21:39:40.045Z,29.045061,43b8,6 [FLog::Network] Disconnect reason received: 277",
    ] {
        let mut p = LogStateParser::new(0.0);
        for line in &real_lines[..5] {
            p.feed_line(line, 10.0);
        }
        assert_eq!(p.info.state, "IN_GAME");
        p.feed_line(real_disc_line, 11.0);
        assert_eq!(
            p.info.state, "DISCONNECTED",
            "expected DISCONNECTED for line: {real_disc_line}"
        );
    }

    // 4. Single-batch replay with Roblox uptime timestamps where Client:Disconnect occurs 60s later (same `now`) -> DISCONNECTED
    let mut p_uptime_expired = LogStateParser::new(0.0);
    for line in &real_lines[..5] {
        p_uptime_expired.feed_line(line, 10.0);
    }
    p_uptime_expired.feed_line(
        "2026-12-15T21:40:39.045Z,88.045061,2098,6,Info [DFLog::NetworkClient] Client:Disconnect",
        10.0,
    );
    assert_eq!(p_uptime_expired.info.state, "DISCONNECTED");
    assert_eq!(p_uptime_expired.info.last_reason, "Connection lost");

    // 5. Cleanup Client:Disconnect #2 already happened during JOINING before Connection accepted -> subsequent Client:Disconnect -> DISCONNECTED
    let mut p_cleanup_in_joining = LogStateParser::new(0.0);
    p_cleanup_in_joining.feed_line(real_lines[0], 1.0);
    p_cleanup_in_joining.feed_line(real_lines[1], 2.0); // doTeleport
    p_cleanup_in_joining.feed_line(real_lines[2], 2.1); // Client:Disconnect #1 (TELEPORTING)
    p_cleanup_in_joining.feed_line(real_lines[3], 2.2); // ! Joining game (JOINING)
    p_cleanup_in_joining.feed_line(
        "2026-12-15T21:39:38.950Z,27.950000,2098,6,Info [DFLog::NetworkClient] Client:Disconnect",
        2.3,
    ); // Client:Disconnect #2 during JOINING
    p_cleanup_in_joining.feed_line(real_lines[4], 2.5); // Connection accepted -> IN_GAME
    assert_eq!(p_cleanup_in_joining.info.state, "IN_GAME");
    p_cleanup_in_joining.feed_line(
        "2026-12-15T21:39:40.045Z,29.045061,2098,6,Info [DFLog::NetworkClient] Client:Disconnect",
        3.5,
    );
    assert_eq!(p_cleanup_in_joining.info.state, "DISCONNECTED");

    // 6. Initial launch (no doTeleport): Client:Disconnect 1s after Connection accepted -> DISCONNECTED
    let mut p_initial = LogStateParser::new(0.0);
    p_initial.feed_line(
        "2026-12-15T21:39:13.664Z,2.664897,43b8,6 [FLog::Output] ! Joining game 'abc' place 8304191830 at 10.182.4.34",
        1.0,
    );
    p_initial.feed_line(real_lines[0], 1.5);
    assert_eq!(p_initial.info.state, "IN_GAME");
    p_initial.feed_line(
        "2026-12-15T21:39:14.845Z,3.845354,4c70,6,Info [DFLog::NetworkClient] Client:Disconnect",
        2.5,
    );
    assert_eq!(p_initial.info.state, "DISCONNECTED");
}

struct FeatureV230Hooks {
    clock: Mutex<f64>,
    live_pids: Mutex<Vec<u32>>,
    ctimes: Mutex<HashMap<u32, f64>>,
    launches: Mutex<Vec<(String, u32)>>,
    killed: Mutex<Vec<u32>>,
    ram_map: Mutex<HashMap<u32, u64>>,
    webhooks: Mutex<Vec<(String, String, u32)>>,
    sys_res: Mutex<SystemResourceInfo>,
    fail_auth_next: Mutex<bool>,
    log_dir: std::path::PathBuf,
}

impl FeatureV230Hooks {
    fn new(log_dir: std::path::PathBuf) -> Self {
        Self {
            clock: Mutex::new(100.0),
            live_pids: Mutex::new(Vec::new()),
            ctimes: Mutex::new(HashMap::new()),
            launches: Mutex::new(Vec::new()),
            killed: Mutex::new(Vec::new()),
            ram_map: Mutex::new(HashMap::new()),
            webhooks: Mutex::new(Vec::new()),
            sys_res: Mutex::new(SystemResourceInfo::default()),
            fail_auth_next: Mutex::new(false),
            log_dir,
        }
    }
}

impl WatchdogHooks for FeatureV230Hooks {
    fn get_pids(&self) -> Vec<u32> {
        self.live_pids.lock().unwrap().clone()
    }
    fn get_visible_pids(&self, candidate_pids: &[u32]) -> Vec<u32> {
        candidate_pids.to_vec()
    }
    fn get_pid_ctime(&self, pid: u32) -> Option<f64> {
        self.ctimes.lock().unwrap().get(&pid).copied()
    }
    fn kill_pid(&self, pid: u32) -> Result<(), String> {
        self.live_pids.lock().unwrap().retain(|&p| p != pid);
        self.killed.lock().unwrap().push(pid);
        Ok(())
    }
    fn launch_protocol(&self, uri: &str) -> Result<Option<u32>, String> {
        let mut launches = self.launches.lock().unwrap();
        let pid = 11000 + (launches.len() as u32) + 1;
        launches.push((uri.to_string(), pid));
        self.live_pids.lock().unwrap().push(pid);
        let now = *self.clock.lock().unwrap();
        self.ctimes.lock().unwrap().insert(pid, 1_700_000_200.0 + now);
        self.ram_map.lock().unwrap().insert(pid, 480);
        let btid = uri
            .split("browsertrackerid:")
            .nth(1)
            .and_then(|s| s.split('+').next())
            .unwrap_or("0");
        let log_path = self
            .log_dir
            .join(format!("0.750.0_20261217T01095{}_Player_{pid}_last.log", launches.len()));
        fs::write(
            log_path,
            format!(
                "[FLog::LogWin32BTId] websiteBTId is {btid}\n\
                 ! Joining game 'g' place 8304191830 at 1.2.3.4\n\
                 [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n"
            ),
        )
        .expect("write mock log");
        Ok(Some(pid))
    }
    fn check_internet(&self) -> bool {
        true
    }
    fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        let mut fa = self.fail_auth_next.lock().unwrap();
        if *fa {
            *fa = false;
            return Err(RobloxApiError::Auth("HTTP 401 unauthorized".to_string()));
        }
        Ok(format!("TKT_{cookie}"))
    }
    fn resolve_share_link(&self, _cookie: &str, _code: &str) -> (String, String) {
        (String::new(), String::new())
    }
    fn tile_windows(
        &self,
        _pids: &[u32],
        _titles: &HashMap<u32, String>,
        _pid_slots: &HashMap<u32, usize>,
        _monitor_index: usize,
        _mode: &str,
        _width: i32,
        _height: i32,
        _gap_px: i32,
    ) -> usize {
        0
    }
    fn get_ram_by_pid(&self, pids: &[u32]) -> HashMap<u32, u64> {
        let map = self.ram_map.lock().unwrap();
        pids.iter()
            .filter_map(|&p| map.get(&p).map(|&mb| (p, mb)))
            .collect()
    }
    fn system_resources(&self) -> SystemResourceInfo {
        self.sys_res.lock().unwrap().clone()
    }
    fn send_webhook(&self, _url: &str, title: &str, desc: &str, color: u32) {
        self.webhooks
            .lock()
            .unwrap()
            .push((title.to_string(), desc.to_string(), color));
    }
    fn clear_cookies(&self) -> bool {
        true
    }
    fn clock_mono(&self) -> f64 {
        *self.clock.lock().unwrap()
    }
    fn wall_clock(&self) -> f64 {
        1_700_000_200.0 + *self.clock.lock().unwrap()
    }
    fn sleep(&self, _secs: f64) {}
    fn player_exe(&self) -> String {
        String::new()
    }
}

#[test]
fn test_health_score_and_join_success_rate() {
    assert_eq!(compute_join_success_rate(0, 0), 100);
    assert_eq!(compute_join_success_rate(4, 3), 75);
    assert_eq!(compute_join_success_rate(2, 5), 100);

    let healthy = compute_health_score("IN_GAME", false, 0, 2, 2, 0, 500);
    assert_eq!(healthy, 100);

    let high_ram = compute_health_score("IN_GAME", false, 1, 4, 3, 0, 2700);
    assert!(high_ram < healthy && high_ram >= 50);

    let fatal = compute_health_score("AUTH_ERROR", true, 5, 5, 1, 3, 400);
    assert!(fatal <= 25);
}

#[test]
fn test_pause_all_resume_all_and_rejoin_countdown() {
    let dir = TempDir::new("rbx_pause_cd");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let hooks = Arc::new(FeatureV230Hooks::new(log_dir.clone()));

    let acc = AccountProfile {
        account_id: "p1".to_string(),
        username: "PauseUser".to_string(),
        user_id: "501".to_string(),
        encrypted_cookie: "c1".to_string(),
        relaunch_cooldown_sec: Some(30),
        ..Default::default()
    };
    let mut cfg = AppConfig::default();
    cfg.launch_stagger_sec = 0;
    let mname = format!("Local\\RAINBLOX_PA_{}", uuid::Uuid::new_v4().simple());
    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![mname])));
    let mut engine = WatchdogEngine::new(
        cfg,
        vec![acc],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir.clone()),
        0.0,
    );
    engine.set_running(true);

    // Pause All prevents launch when not running
    engine.pause_all();
    assert!(engine.is_paused_all());
    let snap_paused = engine.step();
    assert!(snap_paused.paused_all);
    assert_eq!(snap_paused.accounts[0].status, "PAUSED_ALL");
    assert!(hooks.launches.lock().unwrap().is_empty());

    // Resume All launches and enters IN_GAME
    engine.resume_all();
    assert!(!engine.is_paused_all());
    let snap1 = engine.step();
    assert_eq!(snap1.accounts[0].status, "LAUNCHING");

    *hooks.clock.lock().unwrap() = 102.0;
    let snap2 = engine.step();
    assert_eq!(snap2.accounts[0].status, "IN_GAME");
    assert_eq!(snap2.accounts[0].ram_mb, 480);

    // Kill process externally while inside 30s cooldown -> COOLDOWN with countdown
    let pid = snap2.accounts[0].pid.unwrap();
    hooks.kill_pid(pid).unwrap();
    *hooks.clock.lock().unwrap() = 110.0;
    let snap3 = engine.step();
    assert_eq!(snap3.accounts[0].status, "COOLDOWN");
    assert_eq!(snap3.accounts[0].next_rejoin_in_sec, Some(20));

    guard.release();
}

#[test]
fn test_fatal_advice_and_max_retries_fatal_status() {
    for st in [
        "AUTH_ERROR",
        "OUTDATED_CLIENT",
        "ACCOUNT_RESTRICTED",
        "NEED_ADMIN",
        "MAX_RETRIES",
        "RATE_LIMITED",
        "OFFLINE",
    ] {
        let adv = advice_for_status(st, false, "test error").expect("advice exists");
        assert!(!adv.title_th.is_empty());
        assert!(!adv.cause_th.is_empty());
        assert!(!adv.actions.is_empty());
    }
    assert!(advice_for_status("IN_GAME", false, "").is_none());

    let dir = TempDir::new("rbx_maxret");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let hooks = Arc::new(FeatureV230Hooks::new(log_dir.clone()));

    let acc = AccountProfile {
        account_id: "m1".to_string(),
        username: "MaxRetryUser".to_string(),
        user_id: "601".to_string(),
        encrypted_cookie: "c1".to_string(),
        relaunch_cooldown_sec: Some(5),
        max_retries: 1,
        ..Default::default()
    };
    let mut cfg = AppConfig::default();
    cfg.launch_stagger_sec = 0;
    let mname = format!("Local\\RAINBLOX_MR_{}", uuid::Uuid::new_v4().simple());
    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![mname])));
    let mut engine = WatchdogEngine::new(
        cfg,
        vec![acc],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );
    engine.set_running(true);

    // Launch #1 (consecutive_failures -> 1 == max_retries)
    let s1 = engine.step();
    assert_eq!(s1.accounts[0].status, "LAUNCHING");
    let pid = s1.accounts[0].pid.unwrap();
    hooks.kill_pid(pid).unwrap();

    // After cooldown expires, next attempt hits max_retries -> MAX_RETRIES + fatal_paused
    *hooks.clock.lock().unwrap() = 110.0;
    let s2 = engine.step();
    assert_eq!(s2.accounts[0].status, "MAX_RETRIES");
    assert!(s2.accounts[0].fatal_paused);
    assert!(!s2.accounts[0].enabled);

    guard.release();
}

#[test]
fn test_workspace_save_load_apply_preserves_cookies() {
    let dir = TempDir::new("rbx_ws");
    let mgr = WorkspaceManager::new(&dir.path);

    assert!(sanitize_workspace_id("Anime Adventures").contains("anime-adventures"));
    let thai_id = sanitize_workspace_id("ชุดทดสอบ");
    assert!(thai_id.starts_with("ws-"));

    let mut cfg = AppConfig::default();
    cfg.place_id = "2753915549".to_string();
    cfg.game_name = "Blox Fruits".to_string();

    let acc = AccountProfile {
        account_id: "a1".to_string(),
        username: "Runner1".to_string(),
        user_id: "111".to_string(),
        encrypted_cookie: "dpapi:SECRET_STAY_INTACT".to_string(),
        place_id: "2753915549".to_string(),
        group_tag: "Grind".to_string(),
        enabled: true,
        window_rect: Some(AccountWindowRect {
            monitor: 0,
            x: 100,
            y: 50,
            width: 640,
            height: 480,
        }),
        ..Default::default()
    };

    let saved = mgr
        .save_workspace(None, "ชุดทดสอบ Blox Fruits", "Farming preset", &cfg, &[acc.clone()])
        .expect("save workspace");
    let raw_ws = fs::read_to_string(mgr.dir.join(format!("{}.json", saved.id))).unwrap();
    assert!(!raw_ws.contains("SECRET_STAY_INTACT"));

    assert!(mgr.load_workspace("../evil").is_err());

    let list = mgr.list();
    assert_eq!(list.len(), 1);
    let loaded = mgr.load_workspace(&saved.id).expect("load ws");
    assert_eq!(loaded.config.place_id, "2753915549");

    // Mutate current account and verify apply restores workspace settings while preserving cookie
    let mut modified = acc.clone();
    modified.enabled = false;
    modified.group_tag = "Other".to_string();
    modified.encrypted_cookie = "dpapi:NEW_COOKIE".to_string();
    let applied = WorkspaceManager::apply_workspace_to_accounts(&loaded, &[modified]);
    assert!(applied[0].enabled);
    assert_eq!(applied[0].group_tag, "Grind");
    assert_eq!(applied[0].encrypted_cookie, "dpapi:NEW_COOKIE");
    assert_eq!(applied[0].window_rect.as_ref().unwrap().width, 640);

    mgr.delete_workspace(&saved.id).expect("delete");
    assert!(mgr.list().is_empty());
}

#[test]
fn test_custom_window_rect_normalization() {
    let dir = TempDir::new("rbx_rect");
    let store = AccountStore::new(&dir.path.join("accounts.json"));
    let acc = AccountProfile {
        account_id: "r1".to_string(),
        username: "RectUser".to_string(),
        encrypted_cookie: "dpapi:abc".to_string(),
        window_rect: Some(AccountWindowRect {
            monitor: 1,
            x: 50,
            y: 40,
            width: 120,  // clamped to 320
            height: 9999, // clamped to 4320
        }),
        ..Default::default()
    };
    store.upsert(acc).expect("upsert");
    let loaded = store.load();
    let r = loaded[0].window_rect.as_ref().unwrap();
    assert_eq!(r.width, 320);
    assert_eq!(r.height, 4320);
    assert_eq!(r.x, 50);
    assert_eq!(r.y, 40);
}

#[test]
fn test_discord_granular_alert_rules_join_threshold_and_fatal() {
    let dir = TempDir::new("rbx_discord");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let hooks = Arc::new(FeatureV230Hooks::new(log_dir.clone()));

    let acc = AccountProfile {
        account_id: "d1".to_string(),
        username: "DiscordUser".to_string(),
        user_id: "701".to_string(),
        encrypted_cookie: "c1".to_string(),
        relaunch_cooldown_sec: Some(5),
        ..Default::default()
    };
    let mut cfg = AppConfig::default();
    cfg.launch_stagger_sec = 0;
    cfg.discord_webhook_url = "https://discord.com/api/webhooks/123/abc".to_string();
    cfg.discord_alerts = DiscordAlertRules {
        notify_on_join_success: true,
        notify_on_rejoin: true,
        notify_on_rejoin_threshold: true,
        rejoin_threshold_count: 1,
        notify_on_fatal_error: true,
        notify_on_safe_mode_limit: false,
    };

    let mname = format!("Local\\RAINBLOX_DC_{}", uuid::Uuid::new_v4().simple());
    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![mname])));
    let mut engine = WatchdogEngine::new(
        cfg,
        vec![acc],
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );
    engine.set_running(true);

    // 1st launch + join success
    let s1 = engine.step();
    *hooks.clock.lock().unwrap() = 102.0;
    engine.step();
    std::thread::sleep(std::time::Duration::from_millis(80));
    {
        let wh = hooks.webhooks.lock().unwrap();
        assert!(wh.iter().any(|(t, _, _)| t.starts_with("Rejoin:")));
        assert!(wh.iter().any(|(t, _, _)| t.starts_with("Joined Game:")));
    }

    // 2nd launch triggers threshold (> 1)
    hooks.kill_pid(s1.accounts[0].pid.unwrap()).unwrap();
    *hooks.clock.lock().unwrap() = 110.0;
    engine.step();
    std::thread::sleep(std::time::Duration::from_millis(80));
    {
        let wh = hooks.webhooks.lock().unwrap();
        assert!(wh.iter().any(|(t, _, _)| t.starts_with("Frequent Rejoin Alert:")));
    }

    // Auth failure triggers fatal alert; disabling notify_on_fatal_error suppresses it
    hooks.webhooks.lock().unwrap().clear();
    let s2 = engine.step();
    if let Some(pid) = s2.accounts[0].pid {
        hooks.kill_pid(pid).unwrap();
    }
    *hooks.fail_auth_next.lock().unwrap() = true;
    *hooks.clock.lock().unwrap() = 120.0;
    engine.step();
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(hooks
        .webhooks
        .lock()
        .unwrap()
        .iter()
        .any(|(t, _, _)| t.starts_with("Cookie Expired:")));

    guard.release();
}

#[test]
fn test_daily_history_report_sorting_csv_bom_and_json_export() {
    let dir = TempDir::new("rbx_hist");
    let date = "2026-12-17";
    let events = vec![
        HistoryEvent {
            timestamp: "2026-12-17T01:00:00+07:00".to_string(),
            date: date.to_string(),
            account_id: "a1".to_string(),
            account_label: "LowDisc, Acc".to_string(),
            username: "u1".to_string(),
            group_tag: "G1".to_string(),
            game_name: "Anime Adventures".to_string(),
            place_id: "8304191830".to_string(),
            event_type: "DISCONNECT".to_string(),
            status: "DISCONNECTED".to_string(),
            detail: "Lost connection".to_string(),
            ram_mb: 500,
        },
        HistoryEvent {
            timestamp: "2026-12-17T01:01:00+07:00".to_string(),
            date: date.to_string(),
            account_id: "a2".to_string(),
            account_label: "HighDisc".to_string(),
            username: "u2".to_string(),
            group_tag: "G2".to_string(),
            game_name: "Blox Fruits".to_string(),
            place_id: "2753915549".to_string(),
            event_type: "DISCONNECT".to_string(),
            status: "DISCONNECTED".to_string(),
            detail: "Error 277".to_string(),
            ram_mb: 700,
        },
        HistoryEvent {
            timestamp: "2026-12-17T01:02:00+07:00".to_string(),
            date: date.to_string(),
            account_id: "a2".to_string(),
            account_label: "HighDisc".to_string(),
            username: "u2".to_string(),
            group_tag: "G2".to_string(),
            game_name: "Blox Fruits".to_string(),
            place_id: "2753915549".to_string(),
            event_type: "DISCONNECT".to_string(),
            status: "DISCONNECTED".to_string(),
            detail: "Error 277 again".to_string(),
            ram_mb: 900,
        },
    ];
    for ev in &events {
        append_history_event(&dir.path, ev);
    }
    let dates = list_history_dates(&dir.path);
    assert!(dates.contains(&date.to_string()));
    let loaded = load_history_events(&dir.path, date);
    assert_eq!(loaded.len(), 3);

    let report = build_daily_report(date, &loaded, &[]);
    assert_eq!(report.total_disconnects, 3);
    assert_eq!(report.accounts[0].account_id, "a2");
    assert_eq!(report.accounts[0].disconnect_count, 2);
    assert_eq!(report.accounts[0].avg_ram_mb, 800);
    assert_eq!(report.accounts[0].peak_ram_mb, 900);

    let csv = export_daily_report_csv(&report);
    assert!(csv.starts_with('\u{FEFF}'));
    assert!(csv.contains("\"LowDisc, Acc\""));

    let json = export_daily_report_json(&report).expect("json");
    assert!(json.contains("\"HighDisc\""));
}

#[test]
fn test_diagnostics_and_sensitive_redaction_scrubs_all_secrets() {
    let dir = TempDir::new("rbx_diag");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let hooks = Arc::new(FeatureV230Hooks::new(log_dir.clone()));
    let mname = format!("Local\\RAINBLOX_DG_{}", uuid::Uuid::new_v4().simple());
    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![mname])));
    let acc = AccountProfile {
        account_id: "x1".to_string(),
        alias: "SecretAlias".to_string(),
        username: "SecretUser99".to_string(),
        user_id: "999888777".to_string(),
        encrypted_cookie: "dpapi:AAAA1111".to_string(),
        ..Default::default()
    };
    let mut engine = WatchdogEngine::new(
        AppConfig::default(),
        vec![acc],
        hooks,
        Arc::new(|_| Ok("x".to_string())),
        guard.clone(),
        Some(log_dir.clone()),
        0.0,
    );
    let snap = engine.inspect_snapshot();
    let diag = run_diagnostics(
        &AppConfig::default(),
        &snap,
        &dir.path.join("config.json"),
        &dir.path.join("accounts.json"),
        Some(&log_dir),
    );
    assert!(diag.checks.len() >= 7);

    let raw = "cookie=_|WARNING:-DO-NOT-SHARE-THIS.|_SUPERSECRET123 .ROBLOSECURITY=XYZ999 dpapi:QWER1234 gameinfo:TICKET_ABC https://discord.com/api/webhooks/111/secretToken https://www.roblox.com/games/1?privateServerLinkCode=MYVIP99 C:\\Users\\Alice\\AppData\\Local";
    let clean = redact_sensitive_text(raw);
    assert!(!clean.contains("SUPERSECRET123"));
    assert!(!clean.contains("XYZ999"));
    assert!(!clean.contains("QWER1234"));
    assert!(!clean.contains("TICKET_ABC"));
    assert!(!clean.contains("secretToken"));
    assert!(!clean.contains("MYVIP99"));
    assert!(!clean.contains("Alice"));

    let bundle = build_redacted_feedback_bundle(
        "Bug Report",
        "Crash on C:\\Users\\Alice\\Desktop",
        Some(&diag),
        &[raw.to_string()],
        &snap,
    );
    assert!(!bundle.contains("SecretAlias"));
    assert!(!bundle.contains("SecretUser99"));
    assert!(!bundle.contains("999888777"));
    assert!(!bundle.contains("Alice"));
    assert!(bundle.contains("Account #1:"));

    guard.release();
}

#[test]
fn test_safe_mode_assessment_and_engine_concurrency_cap() {
    let mut cfg = AppConfig::default();
    cfg.safe_mode_enabled = true;
    cfg.safe_mode_max_concurrent = 2;
    cfg.safe_mode_min_free_ram_mb = 2048;
    cfg.safe_mode_est_ram_per_account_mb = 800;

    let low_res = SystemResourceInfo {
        total_ram_mb: 8192,
        avail_ram_mb: 2900,
        ram_used_pct: 65,
        cpu_cores: 4,
    };
    let assess = evaluate_safe_mode_launch(&low_res, 1, 3, &cfg);
    assert!(assess.should_warn);
    assert!(assess.over_concurrent_limit);
    assert!(assess.low_ram_warning);
    assert_eq!(assess.allowed_to_launch_now, 1);

    // Engine enforces safe_mode_max_concurrent during step()
    let dir = TempDir::new("rbx_safe_eng");
    let log_dir = dir.path.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let hooks = Arc::new(FeatureV230Hooks::new(log_dir.clone()));
    cfg.launch_stagger_sec = 0;

    let accounts: Vec<AccountProfile> = (1..=3)
        .map(|i| AccountProfile {
            account_id: format!("s{i}"),
            username: format!("Safe{i}"),
            user_id: format!("80{i}"),
            encrypted_cookie: format!("c{i}"),
            ..Default::default()
        })
        .collect();
    let mname = format!("Local\\RAINBLOX_SM_{}", uuid::Uuid::new_v4().simple());
    let guard = Arc::new(MultiInstanceGuard::new(Some(vec![mname])));
    let mut engine = WatchdogEngine::new(
        cfg,
        accounts,
        hooks.clone(),
        Arc::new(|p| Ok(p.account_id.clone())),
        guard.clone(),
        Some(log_dir),
        0.0,
    );
    engine.set_running(true);
    let snap = engine.step();
    assert_eq!(hooks.launches.lock().unwrap().len(), 2);
    assert_eq!(snap.accounts[2].status, "QUEUED");

    guard.release();
}

#[test]
fn test_encrypted_backup_roundtrip_tamper_detection_and_import_safety_validator() {
    let mut cfg = AppConfig::default();
    cfg.discord_webhook_url = "https://discord.com/api/webhooks/123456/token".to_string();
    let bundle = BackupBundle {
        include_cookies: false,
        config: cfg.clone(),
        accounts_metadata: vec![AccountProfile {
            account_id: "b1".to_string(),
            username: "BackupUser".to_string(),
            encrypted_cookie: "dpapi:SHOULD_BE_STRIPPED".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    // Password encryption + roundtrip + tamper detection
    let enc = export_encrypted_backup_password(&bundle, "MyStrongPass99").expect("export pass");
    assert!(!enc.contains("BackupUser"));
    assert!(!enc.contains("SHOULD_BE_STRIPPED"));

    assert!(import_encrypted_backup_password(&enc, "WrongPass").is_err());

    let dec = import_encrypted_backup_password(&enc, "MyStrongPass99").expect("decrypt pass");
    assert_eq!(dec.accounts_metadata.len(), 1);
    assert!(dec.accounts_metadata[0].encrypted_cookie.is_empty());

    let mut tampered: serde_json::Value = serde_json::from_str(&enc).unwrap();
    tampered["mac_b64"] = serde_json::Value::String("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string());
    assert!(import_encrypted_backup_password(&tampered.to_string(), "MyStrongPass99").is_err());

    // DPAPI roundtrip
    let dpapi_enc = export_encrypted_backup_dpapi(&bundle).expect("export dpapi");
    let dpapi_dec = import_encrypted_backup_dpapi(&dpapi_enc).expect("import dpapi");
    assert_eq!(dpapi_dec.config.discord_webhook_url, cfg.discord_webhook_url);

    // Import Safety Validator checks
    let raw_cookie_leak = r#"{"cookie":"_|WARNING:-DO-NOT-SHARE-THIS.|_LEAKED"}"#;
    let raw_rep = validate_raw_import_file(raw_cookie_leak);
    assert_eq!(raw_rep.level, SafetyLevel::Blocked);
    assert!(!raw_rep.is_allowed());

    let mut unsafe_cfg = AppConfig::default();
    unsafe_cfg.discord_webhook_url = "https://evil.example.com/steal".to_string();
    unsafe_cfg.private_server_url = "javascript:alert(1)".to_string();
    let cfg_rep = validate_config_safety(&unsafe_cfg);
    assert_eq!(cfg_rep.level, SafetyLevel::Blocked);

    let safe_rep = validate_backup_bundle(&dec);
    assert_eq!(safe_rep.level, SafetyLevel::Safe);
    assert!(safe_rep.is_allowed());
}
