use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use rainblox::accounts::{normalize_cookie, AccountProfile, AccountStore};
use rainblox::config::{
    build_launch_uri, build_player_protocol_uri, export_config_json, extract_private_server_code,
    import_config_json, load_config, parse_target_override, redact_launch_uri, save_config,
    AppConfig, GamePreset,
};
use rainblox::log_parser::{scan_roblox_log_metadata, LogStateParser};
use rainblox::roblox_api::{send_discord_webhook, ApiBases, RobloxApiError, RobloxAuthClient};
use rainblox::watchdog::{WatchdogEngine, WatchdogHooks};
use rainblox::win32::{clear_roblox_shared_cookies, protect_secret, unprotect_secret, MultiInstanceGuard};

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
