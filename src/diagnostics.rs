use std::fs;
use std::path::Path;
use std::time::Duration;

use chrono::Local;
use regex::Regex;

use crate::config::{AppConfig, APP_VERSION};
use crate::log_parser::list_roblox_player_logs;
use crate::watchdog::MultiWatchdogSnapshot;
use crate::win32::{
    check_tcp_endpoint_ms, default_log_dir, find_roblox_player_exe, get_system_resources, is_admin,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone)]
pub struct DiagnosticCheck {
    pub key: &'static str,
    pub status: DiagStatus,
    pub title_th: &'static str,
    pub title_en: &'static str,
    pub detail_th: String,
    pub detail_en: String,
    pub fix_hint_th: String,
    pub fix_hint_en: String,
}

#[derive(Debug, Clone)]
pub struct DiagnosticReport {
    pub ran_at: String,
    pub checks: Vec<DiagnosticCheck>,
    pub warn_count: usize,
    pub fail_count: usize,
    pub summary_th: String,
    pub summary_en: String,
}

fn dir_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".rainblox_probe_{}.tmp", std::process::id()));
    match fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn run_diagnostics(
    cfg: &AppConfig,
    snapshot: &MultiWatchdogSnapshot,
    config_path: &Path,
    accounts_path: &Path,
    app_log_dir: Option<&Path>,
) -> DiagnosticReport {
    let mut checks = Vec::new();

    // 1. Roblox Client Exe
    match find_roblox_player_exe() {
        Some(exe) => {
            let ver = exe
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            checks.push(DiagnosticCheck {
                key: "roblox_client",
                status: DiagStatus::Ok,
                title_th: "ตัวเกม Roblox Client",
                title_en: "Roblox Client",
                detail_th: format!("พบ RobloxPlayerBeta.exe ({ver})"),
                detail_en: format!("Found RobloxPlayerBeta.exe ({ver})"),
                fix_hint_th: String::new(),
                fix_hint_en: String::new(),
            });
        }
        None => {
            checks.push(DiagnosticCheck {
                key: "roblox_client",
                status: DiagStatus::Fail,
                title_th: "ตัวเกม Roblox Client",
                title_en: "Roblox Client",
                detail_th: "ไม่พบ RobloxPlayerBeta.exe ในเครื่อง".to_string(),
                detail_en: "RobloxPlayerBeta.exe not found".to_string(),
                fix_hint_th: "ติดตั้งหรืออัปเดต Roblox Player จาก roblox.com ก่อนเปิดใช้งาน".to_string(),
                fix_hint_en: "Install or update Roblox Player from roblox.com".to_string(),
            });
        }
    }

    // 2. Internet & Roblox Endpoints
    let timeout = Duration::from_secs(3);
    let r_www = check_tcp_endpoint_ms("www.roblox.com:443", timeout);
    let r_cdn = check_tcp_endpoint_ms("clientsettingscdn.roblox.com:443", timeout);
    let r_auth = check_tcp_endpoint_ms("auth.roblox.com:443", timeout);
    let ep_ok = [r_www.as_ref(), r_cdn.as_ref(), r_auth.as_ref()]
        .iter()
        .filter(|r| r.is_ok())
        .count();
    if ep_ok == 3 {
        let ms_www = r_www.unwrap_or(0);
        let ms_cdn = r_cdn.unwrap_or(0);
        let ms_auth = r_auth.unwrap_or(0);
        checks.push(DiagnosticCheck {
            key: "internet",
            status: DiagStatus::Ok,
            title_th: "อินเทอร์เน็ต & เซิร์ฟเวอร์ Roblox",
            title_en: "Internet & Roblox Endpoints",
            detail_th: format!("เชื่อมต่อครบ 3 จุด (www {ms_www}ms, cdn {ms_cdn}ms, auth {ms_auth}ms)"),
            detail_en: format!("All 3 endpoints reachable (www {ms_www}ms, cdn {ms_cdn}ms, auth {ms_auth}ms)"),
            fix_hint_th: String::new(),
            fix_hint_en: String::new(),
        });
    } else if ep_ok > 0 {
        checks.push(DiagnosticCheck {
            key: "internet",
            status: DiagStatus::Warn,
            title_th: "อินเทอร์เน็ต & เซิร์ฟเวอร์ Roblox",
            title_en: "Internet & Roblox Endpoints",
            detail_th: format!("เชื่อมต่อได้บางส่วน ({ep_ok}/3 จุด)"),
            detail_en: format!("Partial connectivity ({ep_ok}/3 endpoints reachable)"),
            fix_hint_th: "ตรวจสอบ DNS / VPN / Firewall ที่อาจบล็อกบางโดเมนของ Roblox".to_string(),
            fix_hint_en: "Check DNS, VPN, or Firewall rules blocking Roblox hosts".to_string(),
        });
    } else {
        checks.push(DiagnosticCheck {
            key: "internet",
            status: DiagStatus::Fail,
            title_th: "อินเทอร์เน็ต & เซิร์ฟเวอร์ Roblox",
            title_en: "Internet & Roblox Endpoints",
            detail_th: "ไม่สามารถเชื่อมต่อ www.roblox.com / auth.roblox.com ได้".to_string(),
            detail_en: "Cannot reach Roblox servers (www / cdn / auth)".to_string(),
            fix_hint_th: "ตรวจสอบอินเทอร์เน็ต หรือปิด Proxy/Firewall ชั่วคราว".to_string(),
            fix_hint_en: "Verify internet connection or proxy/firewall settings".to_string(),
        });
    }

    // 3. Admin Privileges
    let adm = is_admin();
    let need_adm_cnt = snapshot
        .accounts
        .iter()
        .filter(|a| a.status == "NEED_ADMIN")
        .count();
    if adm {
        checks.push(DiagnosticCheck {
            key: "admin",
            status: DiagStatus::Ok,
            title_th: "สิทธิ์ Administrator",
            title_en: "Administrator Privileges",
            detail_th: "กำลังทำงานด้วยสิทธิ์ Administrator (สามารถปิด/จัดจอ Roblox ทุกสถานะได้)".to_string(),
            detail_en: "Running elevated as Administrator".to_string(),
            fix_hint_th: String::new(),
            fix_hint_en: String::new(),
        });
    } else if need_adm_cnt > 0 {
        checks.push(DiagnosticCheck {
            key: "admin",
            status: DiagStatus::Fail,
            title_th: "สิทธิ์ Administrator",
            title_en: "Administrator Privileges",
            detail_th: format!("บัญชี {need_adm_cnt} ตัวติด NEED_ADMIN เพราะ Roblox รันแบบ Admin"),
            detail_en: format!("{need_adm_cnt} account(s) hit NEED_ADMIN while Rainblox runs non-elevated"),
            fix_hint_th: "กดปุ่ม 'เปิดแบบ Admin' เพื่อยกระดับสิทธิ์ให้จัดการหน้าต่าง Roblox ได้".to_string(),
            fix_hint_en: "Click 'Run as Admin' so Rainblox can terminate elevated Roblox processes".to_string(),
        });
    } else {
        checks.push(DiagnosticCheck {
            key: "admin",
            status: DiagStatus::Warn,
            title_th: "สิทธิ์ Administrator",
            title_en: "Administrator Privileges",
            detail_th: "ทำงานแบบผู้ใช้ทั่วไป (Standard) — ปกติใช้งานได้ ยกเว้นเปิด Roblox แบบ Admin".to_string(),
            detail_en: "Running as Standard user (fine unless Roblox itself is elevated)".to_string(),
            fix_hint_th: "หากสั่งปิดหน้าต่าง Roblox ไม่ได้ ให้กดเปิด Rainblox แบบ Admin".to_string(),
            fix_hint_en: "Relaunch as Admin if Roblox refuses to close".to_string(),
        });
    }

    // 4. Roblox Log Path
    let rbx_logs = default_log_dir();
    if rbx_logs.is_dir() {
        let metas = list_roblox_player_logs(&rbx_logs, 10);
        checks.push(DiagnosticCheck {
            key: "roblox_logs",
            status: DiagStatus::Ok,
            title_th: "โฟลเดอร์ Log ของ Roblox",
            title_en: "Roblox Log Path",
            detail_th: format!("พร้อมใช้งาน ({} ไฟล์ล่าสุด)", metas.len()),
            detail_en: format!("Readable ({} recent player logs found)", metas.len()),
            fix_hint_th: String::new(),
            fix_hint_en: String::new(),
        });
    } else {
        checks.push(DiagnosticCheck {
            key: "roblox_logs",
            status: DiagStatus::Fail,
            title_th: "โฟลเดอร์ Log ของ Roblox",
            title_en: "Roblox Log Path",
            detail_th: "ไม่พบโฟลเดอร์ %LOCALAPPDATA%\\Roblox\\logs".to_string(),
            detail_en: "Roblox logs directory not found".to_string(),
            fix_hint_th: "ลองเปิดเกม Roblox อย่างน้อย 1 ครั้งเพื่อให้สร้างโฟลเดอร์ logs".to_string(),
            fix_hint_en: "Launch Roblox once to initialize the logs directory".to_string(),
        });
    }

    // 5. App Data / Config / Log Writability
    let cfg_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    let acc_dir = accounts_path.parent().unwrap_or_else(|| Path::new("."));
    let app_log_ok = app_log_dir.map(dir_writable).unwrap_or(true);
    if dir_writable(cfg_dir) && dir_writable(acc_dir) && app_log_ok {
        checks.push(DiagnosticCheck {
            key: "app_paths",
            status: DiagStatus::Ok,
            title_th: "สิทธิ์เขียนไฟล์ Config / Logs",
            title_en: "App Config & Log Storage",
            detail_th: "สามารถอ่านและบันทึก config.json, accounts.json และ logs ได้ปกติ".to_string(),
            detail_en: "Config, account store, and app logs directories are writable".to_string(),
            fix_hint_th: String::new(),
            fix_hint_en: String::new(),
        });
    } else {
        checks.push(DiagnosticCheck {
            key: "app_paths",
            status: DiagStatus::Fail,
            title_th: "สิทธิ์เขียนไฟล์ Config / Logs",
            title_en: "App Config & Log Storage",
            detail_th: "ไม่สามารถเขียนไฟล์ในโฟลเดอร์โปรแกรมได้".to_string(),
            detail_en: "Cannot write to config or log folder".to_string(),
            fix_hint_th: "ย้ายโปรแกรมออกจาก Program Files หรือเปิดด้วยสิทธิ์ Admin".to_string(),
            fix_hint_en: "Move Rainblox to a user-writable folder or run as Admin".to_string(),
        });
    }

    // 6. Multi-Instance Guard
    let multi_st = snapshot.multi_lock_status.as_str();
    let (m_status, m_th, m_en, mh_th, mh_en) = match multi_st {
        "ACTIVE" | "SHARED" => (
            DiagStatus::Ok,
            format!("Multi-Instance พร้อมใช้งาน ({multi_st})"),
            format!("Multi-Instance lock active ({multi_st})"),
            String::new(),
            String::new(),
        ),
        "BLOCKED" => (
            DiagStatus::Fail,
            "Multi-Instance ถูกบล็อก (Roblox เปิดค้างอยู่ก่อนหน้า)".to_string(),
            "Multi-Instance mutex blocked by an existing Roblox process".to_string(),
            "กดปุ่ม 'Multi-Instance (BLOCKED)' เพื่อปิด Roblox เดิมและปลดล็อก".to_string(),
            "Click the Multi-Instance pill to close existing Roblox and unlock".to_string(),
        ),
        _ => (
            DiagStatus::Warn,
            "Multi-Instance ปิดอยู่".to_string(),
            "Multi-Instance lock is disabled".to_string(),
            "เปิดใช้งาน Multi-Instance หากต้องการเปิดหลายไอดีพร้อมกัน".to_string(),
            "Enable Multi-Instance if launching more than one account".to_string(),
        ),
    };
    checks.push(DiagnosticCheck {
        key: "multi_instance",
        status: m_status,
        title_th: "ระบบเปิดหลายจอ (Multi-Instance)",
        title_en: "Multi-Instance Lock",
        detail_th: m_th,
        detail_en: m_en,
        fix_hint_th: mh_th,
        fix_hint_en: mh_en,
    });

    // 7. System RAM & Safe Mode headroom
    let res = get_system_resources();
    let ram_status = if res.avail_ram_mb < cfg.safe_mode_min_free_ram_mb {
        DiagStatus::Warn
    } else {
        DiagStatus::Ok
    };
    checks.push(DiagnosticCheck {
        key: "resources",
        status: ram_status,
        title_th: "หน่วยความจำและ CPU เครื่อง",
        title_en: "System RAM & CPU",
        detail_th: format!(
            "RAM ว่าง {} MB / {} MB (ใช้ไป {}%) • CPU {} threads",
            res.avail_ram_mb, res.total_ram_mb, res.ram_used_pct, res.cpu_cores
        ),
        detail_en: format!(
            "Free RAM {} MB / {} MB ({}% used) • {} CPU threads",
            res.avail_ram_mb, res.total_ram_mb, res.ram_used_pct, res.cpu_cores
        ),
        fix_hint_th: if ram_status == DiagStatus::Warn {
            "แนะนำเปิด Safe Mode / Potato Mode หรือลดจำนวนจอที่เปิดพร้อมกัน".to_string()
        } else {
            String::new()
        },
        fix_hint_en: if ram_status == DiagStatus::Warn {
            "Consider enabling Safe Mode / Potato Mode or lowering concurrent windows".to_string()
        } else {
            String::new()
        },
    });

    // 8. Account Error Readiness
    let auth_errs = snapshot
        .accounts
        .iter()
        .filter(|a| a.status == "AUTH_ERROR")
        .count();
    let fatal_errs = snapshot
        .accounts
        .iter()
        .filter(|a| {
            matches!(
                a.status.as_str(),
                "OUTDATED_CLIENT" | "ACCOUNT_RESTRICTED" | "MAX_RETRIES"
            )
        })
        .count();
    if auth_errs > 0 || fatal_errs > 0 {
        checks.push(DiagnosticCheck {
            key: "accounts_health",
            status: DiagStatus::Warn,
            title_th: "สุขภาพบัญชีและ Cookie",
            title_en: "Account & Cookie Health",
            detail_th: format!("พบ Cookie หมดอายุ {auth_errs} บัญชี, หยุดเพราะ Error {fatal_errs} บัญชี"),
            detail_en: format!("{auth_errs} expired cookie(s), {fatal_errs} fatal/paused account(s)"),
            fix_hint_th: "ใช้ปุ่มแก้ไขที่แนะนำบนการ์ดบัญชีหรือกด 'ตรวจ Cookie'".to_string(),
            fix_hint_en: "Use the recommended fix button on the affected card or 'Verify Cookies'".to_string(),
        });
    } else {
        checks.push(DiagnosticCheck {
            key: "accounts_health",
            status: DiagStatus::Ok,
            title_th: "สุขภาพบัญชีและ Cookie",
            title_en: "Account & Cookie Health",
            detail_th: format!("ปกติทั้งหมด ({} บัญชี)", snapshot.accounts.len()),
            detail_en: format!("All {} account(s) clear of fatal errors", snapshot.accounts.len()),
            fix_hint_th: String::new(),
            fix_hint_en: String::new(),
        });
    }

    let warn_count = checks
        .iter()
        .filter(|c| c.status == DiagStatus::Warn)
        .count();
    let fail_count = checks
        .iter()
        .filter(|c| c.status == DiagStatus::Fail)
        .count();

    let summary_th = if fail_count == 0 && warn_count == 0 {
        "ระบบพร้อมใช้งานเต็มรูปแบบ ไม่พบความผิดปกติ".to_string()
    } else {
        format!("พบปัญหาสำคัญ {fail_count} รายการ และคำเตือน {warn_count} รายการ")
    };
    let summary_en = if fail_count == 0 && warn_count == 0 {
        "All systems healthy — no anomalies detected.".to_string()
    } else {
        format!("Detected {fail_count} critical issue(s) and {warn_count} warning(s).")
    };

    DiagnosticReport {
        ran_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        checks,
        warn_count,
        fail_count,
        summary_th,
        summary_en,
    }
}

pub fn redact_sensitive_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let re_cookie_warn =
        Regex::new(r"_\|WARNING:-DO-NOT-SHARE-THIS\.\|_[A-Za-z0-9+/=._-]+").expect("re");
    let re_cookie_kv = Regex::new(r"(?i)\.ROBLOSECURITY=[^\s;\x22']+").expect("re");
    let re_dpapi = Regex::new(r"dpapi:[A-Za-z0-9+/=]+").expect("re");
    let re_ticket = Regex::new(r"gameinfo:[^+\s]+").expect("re");
    let re_webhook =
        Regex::new(r"https?://(?:ptb\.|canary\.)?discord(?:app)?\.com/api/webhooks/[^\s\x22'<>]+")
            .expect("re");
    let re_link_code = Regex::new(r"(?i)(privateServerLinkCode|linkCode|code)=[A-Za-z0-9_-]+")
        .expect("re");
    let re_win_user = Regex::new(r"([A-Za-z]:\\Users\\)[^\\\r\n\s\x22]+").expect("re");

    let s = re_cookie_warn.replace_all(raw, "<COOKIE_REDACTED>");
    let s = re_cookie_kv.replace_all(&s, ".ROBLOSECURITY=<REDACTED>");
    let s = re_dpapi.replace_all(&s, "dpapi:<REDACTED>");
    let s = re_ticket.replace_all(&s, "gameinfo:<REDACTED>");
    let s = re_webhook.replace_all(&s, "https://discord.com/api/webhooks/<REDACTED>");
    let s = re_link_code.replace_all(&s, "$1=<REDACTED>");
    let s = re_win_user.replace_all(&s, "$1<USER>");
    s.into_owned()
}

pub fn build_redacted_feedback_bundle(
    category: &str,
    user_note: &str,
    diag: Option<&DiagnosticReport>,
    recent_logs: &[String],
    snapshot: &MultiWatchdogSnapshot,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "=== Rainblox Feedback & Redacted Diagnostics ===\nVersion: {APP_VERSION}\nTime: {}\nCategory: {category}\n\n",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    ));
    out.push_str("--- User Description ---\n");
    out.push_str(&redact_sensitive_text(user_note.trim()));
    out.push_str("\n\n--- System & Watchdog Summary (Anonymized) ---\n");
    out.push_str(&format!(
        "Watchdog Running: {}\nPaused All: {}\nAdmin: {}\nMulti-Instance: {}\nTotal Accounts: {}\nActive Roblox PIDs: {}\nTotal Roblox RAM: {} MB\nSystem Free RAM: {} MB / {} MB ({} CPU threads)\n",
        snapshot.running,
        snapshot.paused_all,
        snapshot.is_admin,
        snapshot.multi_lock_status,
        snapshot.accounts.len(),
        snapshot.all_pids.len(),
        snapshot.total_roblox_ram_mb,
        snapshot.system_resources.avail_ram_mb,
        snapshot.system_resources.total_ram_mb,
        snapshot.system_resources.cpu_cores,
    ));

    out.push_str("\n--- Account States (Identifiers Scrubbed) ---\n");
    for (idx, acc) in snapshot.accounts.iter().enumerate() {
        out.push_str(&format!(
            "Account #{}: status={}, enabled={}, health={}/100, disconnects={}, rejoins={}, join_rate={}%, ram={}MB\n",
            idx + 1,
            acc.status,
            acc.enabled,
            acc.health_score,
            acc.disconnect_count,
            acc.rejoin_count,
            acc.join_success_rate_pct,
            acc.ram_mb,
        ));
    }

    if let Some(d) = diag {
        out.push_str(&format!(
            "\n--- Diagnostics ({}) ---\nSummary: {}\n",
            d.ran_at, d.summary_en
        ));
        for c in &d.checks {
            let tag = match c.status {
                DiagStatus::Ok => "OK",
                DiagStatus::Warn => "WARN",
                DiagStatus::Fail => "FAIL",
            };
            out.push_str(&format!(
                "[{tag}] {}: {}\n",
                c.title_en,
                redact_sensitive_text(&c.detail_en)
            ));
        }
    }

    out.push_str("\n--- Recent Logs (Last 40 lines, Redacted) ---\n");
    let start = recent_logs.len().saturating_sub(40);
    for line in &recent_logs[start..] {
        out.push_str(&redact_sensitive_text(line));
        out.push('\n');
    }
    out
}

pub fn whats_new_entries(lang: &str) -> Vec<(&'static str, &'static str)> {
    if lang.eq_ignore_ascii_case("en") {
        vec![
            ("Dashboard Overview", "Single-glance KPI cards for In-Game, Rejoining, Paused, Errors, live RAM bar, and Latest Error banner."),
            ("Pause All / Resume All & Countdowns", "Global Watchdog pause/resume button plus live next-rejoin and periodic-restart countdowns per card."),
            ("Account Health Score", "Real-time 0-100 health score combining disconnects, join success rate %, consecutive failures, and RAM usage."),
            ("Fatal Error Recovery Advice", "Human-readable root causes with one-click Fix buttons on cards (Quick Login, Update, Run as Admin, Reset)."),
            ("Workspaces", "Save and switch full workspace profiles (game presets, window layouts, and per-account rules) without touching cookies."),
            ("Per-Account Window Rect & Preview", "Assign exact X/Y/W/H or capture live Roblox windows with an interactive 16:9 layout preview before applying."),
            ("Granular Discord Alerts", "Toggle alerts individually for Join Success, Rejoins, Rejoin > X threshold, Fatal Errors, and Safe Mode limits."),
            ("Daily Reports & CSV/JSON Export", "Inspect daily disconnect rankings and export BOM-safe CSV or JSON reports."),
            ("System Diagnostics & Safe Mode", "8-point system/network/admin/path checker plus Safe Mode resource cap warnings before multi-launching."),
            ("Encrypted Backup & Import Safety", "Password (PBKDF2 + ChaCha20 + HMAC) or DPAPI encrypted backups with pre-import safety scanning."),
            ("Thai Timing Tooltips & Batch Ops", "Short Thai explanations on timeout/cooldown/grace settings, multi-filter search, and batch actions."),
        ]
    } else {
        vec![
            ("หน้า Dashboard ภาพรวมเดียว", "การ์ด KPI สรุปจำนวนบัญชีที่กำลังเล่น, กำลังรีจอยน์, พักใช้งาน, Error ล่าสุด พร้อมแถบ RAM สด"),
            ("Pause All / Resume All & นับถอยหลัง", "ปุ่มพัก/เดินเครื่องรีจอยน์ทั้งหมดทันที พร้อมตัวนับถอยหลังรีจอยน์ครั้งถัดไปบนการ์ดแต่ละบัญชี"),
            ("ระบบ Health Score รายบัญชี", "คะแนนสุขภาพ 0-100 จากจำนวนหลุด, % เข้าเกมสำเร็จ และการใช้ RAM แบบเรียลไทม์"),
            ("คำแนะนำแก้ Fatal Error แบบกดปุ่มเดียว", "แสดงสาเหตุภาษาไทยพร้อมปุ่มแก้ไขที่แนะนำ (เช่น ต่ออายุ Quick Login, เปิดแบบ Admin, รีเซ็ตและลองใหม่)"),
            ("Workspace หลายชุด", "บันทึกและสลับชุดตั้งค่าตามเกมหรือชุดทดสอบ (เก็บค่าเกมและตำแหน่งจอ โดยไม่ยุ่งกับ Cookie)"),
            ("ตำแหน่ง/ขนาดหน้าต่างรายบัญชี + Preview", "ตั้งค่า X/Y/W/H หรือจับจากหน้าต่างจริง พร้อมภาพจำลอง 16:9 ก่อนกด Apply"),
            ("แจ้งเตือน Discord แบบเลือกเหตุการณ์ละเอียด", "เลือกเปิด-ปิดแยกได้ทั้ง เข้าเกมสำเร็จ, รีจอยน์, รีจอยน์เกิน X ครั้ง, Fatal Error และ Safe Mode"),
            ("Export รายงานประวัติรายวัน CSV / JSON", "ดูอันดับบัญชีที่หลุดบ่อยรายวัน และส่งออกเป็น CSV (เปิดใน Excel ภาษาไทยไม่เพี้ยน) หรือ JSON"),
            ("Diagnose ตรวจระบบ + Safe Mode", "ตรวจตัวเกม, เน็ต, สิทธิ์ Admin, Log Path และเตือนก่อนเปิดหลายบัญชีเมื่อ RAM/จำนวนจอเกินกำหนด"),
            ("Backup/Restore เข้ารหัส + ตรวจความปลอดภัย", "สำรองข้อมูลแบบเข้ารหัสด้วยรหัสผ่านหรือ DPAPI พร้อมสแกนความเสี่ยงก่อนนำเข้าไฟล์"),
            ("คำอธิบายภาษาไทย + กรองและทำงานเป็นชุด", "เพิ่มคำแนะนำใต้ค่า timeout/cooldown/grace พร้อมตัวกรองตามเกม กลุ่ม สถานะ Error และสั่งงานเป็นชุด"),
        ]
    }
}
