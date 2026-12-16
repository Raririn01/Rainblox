use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::watchdog::AccountSnapshot;
use crate::win32::SystemResourceInfo;

pub fn compute_join_success_rate(launch_attempts: u32, join_success_count: u32) -> u8 {
    if launch_attempts == 0 {
        return 100;
    }
    let clamped_ok = join_success_count.min(launch_attempts) as f64;
    ((clamped_ok / launch_attempts as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

pub fn compute_health_score(
    status: &str,
    fatal_paused: bool,
    disconnect_count: u32,
    launch_attempts: u32,
    join_success_count: u32,
    consecutive_failures: u32,
    ram_mb: u64,
) -> u8 {
    let mut score: i32 = 100;

    if fatal_paused
        || matches!(
            status,
            "AUTH_ERROR" | "OUTDATED_CLIENT" | "ACCOUNT_RESTRICTED" | "NEED_ADMIN" | "MAX_RETRIES"
        )
    {
        score -= 50;
    } else if matches!(
        status,
        "ERROR_DIALOG"
            | "FROZEN"
            | "DISCONNECTED"
            | "OFFLINE"
            | "RATE_LIMITED"
            | "TRAY_ONLY"
            | "HOME_APP"
            | "NOT_RUNNING"
    ) {
        score -= 18;
    }

    if launch_attempts > 0 {
        let rate = compute_join_success_rate(launch_attempts, join_success_count) as f32;
        score -= ((100.0 - rate) * 0.30).round() as i32;
    }

    score -= (disconnect_count as i32 * 4).min(25);
    score -= (consecutive_failures as i32 * 8).min(25);

    if ram_mb > 2500 {
        score -= 20;
    } else if ram_mb > 1500 {
        score -= 10;
    }

    score.clamp(0, 100) as u8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryActionKind {
    RenewQuickLogin,
    EditCookie,
    OpenRobloxUpdate,
    RetryLaunch,
    OpenRobloxWeb,
    RunAsAdmin,
    OpenDiagnose,
    IncreaseStagger,
    EditPolicy,
}

#[derive(Debug, Clone)]
pub struct RecoveryAction {
    pub kind: RecoveryActionKind,
    pub label_th: &'static str,
    pub label_en: &'static str,
}

#[derive(Debug, Clone)]
pub struct FatalAdvice {
    pub title_th: &'static str,
    pub title_en: &'static str,
    pub cause_th: &'static str,
    pub cause_en: &'static str,
    pub actions: Vec<RecoveryAction>,
}

pub fn advice_for_status(
    status: &str,
    fatal_paused: bool,
    last_event: &str,
) -> Option<FatalAdvice> {
    match status {
        "AUTH_ERROR" => Some(FatalAdvice {
            title_th: "Cookie หมดอายุหรือถูกปฏิเสธ",
            title_en: "Cookie Expired or Rejected",
            cause_th: "Roblox ปฏิเสธ Token/Cookie ของบัญชีนี้ จึงหยุดรีจอยน์เพื่อป้องกันวนลูปผิดพลาด",
            cause_en: "Roblox rejected this account's cookie/token, so Auto-Rejoin stopped to prevent an auth loop.",
            actions: vec![
                RecoveryAction {
                    kind: RecoveryActionKind::RenewQuickLogin,
                    label_th: "ต่ออายุ Quick Login",
                    label_en: "Renew Quick Login",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::EditCookie,
                    label_th: "แก้ Cookie",
                    label_en: "Edit Cookie",
                },
            ],
        }),
        "OUTDATED_CLIENT" => Some(FatalAdvice {
            title_th: "Roblox เวอร์ชันเก่าเกินไป (Error 280)",
            title_en: "Roblox Client Outdated (Error 280)",
            cause_th: "ตัวเกม RobloxPlayerBeta ในเครื่องล้าสมัยกว่าที่เซิร์ฟเวอร์กำหนด",
            cause_en: "Installed RobloxPlayerBeta is older than the required server version.",
            actions: vec![
                RecoveryAction {
                    kind: RecoveryActionKind::OpenRobloxUpdate,
                    label_th: "เปิดเว็บ/อัปเดต Roblox",
                    label_en: "Update Roblox",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::RetryLaunch,
                    label_th: "ลองเปิดใหม่อีกครั้ง",
                    label_en: "Retry Launch",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::OpenDiagnose,
                    label_th: "ตรวจระบบ (Diagnose)",
                    label_en: "Run Diagnose",
                },
            ],
        }),
        "ACCOUNT_RESTRICTED" => Some(FatalAdvice {
            title_th: "บัญชีถูกจำกัดหรือแบน (Error 600/610)",
            title_en: "Account Restricted or Banned (600/610)",
            cause_th: "บัญชีติดโทษแบนจากเกมหรือระบบของ Roblox จึงหยุดอัตโนมัติ",
            cause_en: "This account received a moderation or experience ban notice from Roblox.",
            actions: vec![
                RecoveryAction {
                    kind: RecoveryActionKind::OpenRobloxWeb,
                    label_th: "ตรวจสถานะที่เว็บ Roblox",
                    label_en: "Check Roblox Account",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::RetryLaunch,
                    label_th: "รีเซ็ตและลองใหม่",
                    label_en: "Reset & Retry",
                },
            ],
        }),
        "NEED_ADMIN" => Some(FatalAdvice {
            title_th: "ไม่มีสิทธิ์ปิดหน้าต่าง Roblox เดิม",
            title_en: "Administrator Privilege Required",
            cause_th: "หน้าต่าง Roblox กำลังรันด้วยสิทธิ์ Administrator ทำให้โปรแกรมธรรมดาสั่งปิดไม่ได้",
            cause_en: "Roblox is running elevated as Administrator, blocking normal process termination.",
            actions: vec![
                RecoveryAction {
                    kind: RecoveryActionKind::RunAsAdmin,
                    label_th: "รีสตาร์ทแบบ Admin",
                    label_en: "Relaunch as Admin",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::OpenDiagnose,
                    label_th: "ตรวจสิทธิ์ (Diagnose)",
                    label_en: "Run Diagnose",
                },
            ],
        }),
        "MAX_RETRIES" => Some(FatalAdvice {
            title_th: "ลองรีจอยน์ครบโควตาสูงสุดแล้ว",
            title_en: "Max Consecutive Retries Reached",
            cause_th: "บัญชีหลุดหรือเข้าเกมไม่สำเร็จติดต่อกันเกินค่า Max Retries ที่ตั้งไว้ จึงพักอัตโนมัติ",
            cause_en: "Account failed to stay in game across consecutive attempts and reached Max Retries.",
            actions: vec![
                RecoveryAction {
                    kind: RecoveryActionKind::RetryLaunch,
                    label_th: "รีเซ็ตตัวนับ & เปิดใหม่",
                    label_en: "Reset Counter & Launch",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::EditPolicy,
                    label_th: "ปรับ Max Retries",
                    label_en: "Edit Policy",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::OpenDiagnose,
                    label_th: "ตรวจระบบ (Diagnose)",
                    label_en: "Run Diagnose",
                },
            ],
        }),
        "RATE_LIMITED" => Some(FatalAdvice {
            title_th: "Roblox จำกัดความถี่ชั่วคราว (HTTP 429)",
            title_en: "Roblox Rate Limit (HTTP 429)",
            cause_th: "ส่งคำขอเข้าเกมถี่เกินไป ระบบกำลังหน่วงรอ 60 วินาที",
            cause_en: "Too many auth/join requests sent in a short window; backing off for 60s.",
            actions: vec![
                RecoveryAction {
                    kind: RecoveryActionKind::IncreaseStagger,
                    label_th: "เพิ่มเวลาเว้นช่วงเปิด (+5s)",
                    label_en: "Increase Stagger (+5s)",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::OpenDiagnose,
                    label_th: "ตรวจการเชื่อมต่อ",
                    label_en: "Diagnose Network",
                },
            ],
        }),
        "OFFLINE" => Some(FatalAdvice {
            title_th: "ไม่พบการเชื่อมต่ออินเทอร์เน็ต",
            title_en: "Network / Roblox Endpoint Offline",
            cause_th: "ไม่สามารถติดต่อเซิร์ฟเวอร์ Roblox ได้ ระบบจะรอจนกว่าเน็ตกลับมา",
            cause_en: "Cannot reach Roblox servers; waiting until connectivity returns.",
            actions: vec![
                RecoveryAction {
                    kind: RecoveryActionKind::OpenDiagnose,
                    label_th: "ตรวจเน็ต (Diagnose)",
                    label_en: "Run Diagnose",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::RetryLaunch,
                    label_th: "ลองใหม่ทันที",
                    label_en: "Retry Now",
                },
            ],
        }),
        _ if fatal_paused => Some(FatalAdvice {
            title_th: "บัญชีหยุดทำงานอัตโนมัติ (Fatal Error)",
            title_en: "Account Auto-Paused (Fatal Error)",
            cause_th: if last_event.is_empty() {
                "พบข้อผิดพลาดร้ายแรงและหยุดพักบัญชีเพื่อความปลอดภัย"
            } else {
                "พบข้อผิดพลาดร้ายแรง ดูรายละเอียดด้านบนแล้วกดลองใหม่หรือตรวจระบบ"
            },
            cause_en: "A fatal error paused this account automatically. Review the message and retry or run diagnostics.",
            actions: vec![
                RecoveryAction {
                    kind: RecoveryActionKind::RetryLaunch,
                    label_th: "รีเซ็ตและลองใหม่",
                    label_en: "Reset & Retry",
                },
                RecoveryAction {
                    kind: RecoveryActionKind::OpenDiagnose,
                    label_th: "ตรวจระบบ (Diagnose)",
                    label_en: "Run Diagnose",
                },
            ],
        }),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct SafeModeAssessment {
    pub safe_mode_enabled: bool,
    pub currently_running: usize,
    pub requested_new: usize,
    pub max_concurrent: usize,
    pub avail_ram_mb: u64,
    pub total_ram_mb: u64,
    pub min_free_ram_mb: u64,
    pub est_ram_per_account_mb: u64,
    pub estimated_needed_ram_mb: u64,
    pub cpu_cores: usize,
    pub allowed_to_launch_now: usize,
    pub over_concurrent_limit: bool,
    pub low_ram_warning: bool,
    pub low_cpu_warning: bool,
    pub should_warn: bool,
    pub warnings_th: Vec<String>,
    pub warnings_en: Vec<String>,
}

pub fn evaluate_safe_mode_launch(
    res: &SystemResourceInfo,
    currently_running: usize,
    requested_new: usize,
    cfg: &AppConfig,
) -> SafeModeAssessment {
    let est_per = if cfg.potato_textures || cfg.low_graphics_mode {
        (cfg.safe_mode_est_ram_per_account_mb * 7 / 10).max(200)
    } else {
        cfg.safe_mode_est_ram_per_account_mb.max(150)
    };
    let estimated_needed_ram_mb = (requested_new as u64).saturating_mul(est_per);
    let projected_total = currently_running + requested_new;
    let over_concurrent_limit = projected_total > cfg.safe_mode_max_concurrent;

    let remaining_after = res.avail_ram_mb.saturating_sub(estimated_needed_ram_mb);
    let low_ram_warning =
        res.avail_ram_mb < cfg.safe_mode_min_free_ram_mb || remaining_after < cfg.safe_mode_min_free_ram_mb;
    let low_cpu_warning = projected_total > res.cpu_cores.saturating_mul(2).max(2);

    let concurrent_slots = cfg
        .safe_mode_max_concurrent
        .saturating_sub(currently_running);
    let ram_budget_slots = (res
        .avail_ram_mb
        .saturating_sub(cfg.safe_mode_min_free_ram_mb)
        / est_per.max(1)) as usize;

    let allowed_to_launch_now = if cfg.safe_mode_enabled {
        requested_new.min(concurrent_slots).min(ram_budget_slots)
    } else {
        requested_new
    };

    let mut warnings_th = Vec::new();
    let mut warnings_en = Vec::new();

    if over_concurrent_limit {
        warnings_th.push(format!(
            "จำนวนจอรวมจะเกินขีดจำกัด Safe Mode ({projected_total}/{} จอ)",
            cfg.safe_mode_max_concurrent
        ));
        warnings_en.push(format!(
            "Total active sessions ({projected_total}) exceeds Safe Mode cap ({})",
            cfg.safe_mode_max_concurrent
        ));
    }
    if low_ram_warning {
        warnings_th.push(format!(
            "RAM ว่าง {} MB (ต้องใช้ราว {} MB + เหลือสำรอง {} MB) — เสี่ยงค้าง/เด้ง",
            res.avail_ram_mb, estimated_needed_ram_mb, cfg.safe_mode_min_free_ram_mb
        ));
        warnings_en.push(format!(
            "Available RAM is {} MB (est. {} MB needed + {} MB reserve)",
            res.avail_ram_mb, estimated_needed_ram_mb, cfg.safe_mode_min_free_ram_mb
        ));
    }
    if low_cpu_warning {
        warnings_th.push(format!(
            "จำนวนจอ ({projected_total}) สูงกว่าแกน CPU ({} threads)",
            res.cpu_cores
        ));
        warnings_en.push(format!(
            "Session count ({projected_total}) is high for {} CPU threads",
            res.cpu_cores
        ));
    }

    let should_warn = cfg.safe_mode_enabled
        && requested_new > 0
        && (over_concurrent_limit || low_ram_warning || low_cpu_warning);

    SafeModeAssessment {
        safe_mode_enabled: cfg.safe_mode_enabled,
        currently_running,
        requested_new,
        max_concurrent: cfg.safe_mode_max_concurrent,
        avail_ram_mb: res.avail_ram_mb,
        total_ram_mb: res.total_ram_mb,
        min_free_ram_mb: cfg.safe_mode_min_free_ram_mb,
        est_ram_per_account_mb: est_per,
        estimated_needed_ram_mb,
        cpu_cores: res.cpu_cores,
        allowed_to_launch_now,
        over_concurrent_limit,
        low_ram_warning,
        low_cpu_warning,
        should_warn,
        warnings_th,
        warnings_en,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEvent {
    pub timestamp: String,
    pub date: String,
    pub account_id: String,
    pub account_label: String,
    pub username: String,
    pub group_tag: String,
    pub game_name: String,
    pub place_id: String,
    pub event_type: String, // LAUNCH | JOIN_SUCCESS | DISCONNECT | REJOIN | FATAL_ERROR
    pub status: String,
    pub detail: String,
    pub ram_mb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyAccountSummary {
    pub account_id: String,
    pub account_label: String,
    pub username: String,
    pub group_tag: String,
    pub game_name: String,
    pub disconnect_count: u32,
    pub rejoin_count: u32,
    pub launch_attempts: u32,
    pub join_success_count: u32,
    pub join_success_rate_pct: u8,
    pub fatal_error_count: u32,
    pub avg_ram_mb: u64,
    pub peak_ram_mb: u64,
    pub last_status: String,
    pub last_error: String,
    pub health_score: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyReport {
    pub date: String,
    pub generated_at: String,
    pub total_events: usize,
    pub total_disconnects: u32,
    pub total_rejoins: u32,
    pub total_fatal_errors: u32,
    pub accounts: Vec<DailyAccountSummary>,
}

pub fn append_history_event(log_dir: &Path, ev: &HistoryEvent) {
    if fs::create_dir_all(log_dir).is_err() {
        return;
    }
    let date = if ev.date.trim().is_empty() {
        Local::now().format("%Y-%m-%d").to_string()
    } else {
        ev.date.trim().to_string()
    };
    let path = log_dir.join(format!("history-{date}.jsonl"));
    if let Ok(line) = serde_json::to_string(ev) {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{line}");
        }
    }
}

pub fn list_history_dates(log_dir: &Path) -> Vec<String> {
    let mut dates = BTreeSet::new();
    dates.insert(Local::now().format("%Y-%m-%d").to_string());
    if let Ok(rd) = fs::read_dir(log_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(rest) = name.strip_prefix("history-") {
                if let Some(date) = rest.strip_suffix(".jsonl") {
                    if !date.trim().is_empty() {
                        dates.insert(date.trim().to_string());
                    }
                }
            }
        }
    }
    let mut out: Vec<String> = dates.into_iter().collect();
    out.sort_by(|a, b| b.cmp(a));
    out
}

pub fn load_history_events(log_dir: &Path, date: &str) -> Vec<HistoryEvent> {
    let path = log_dir.join(format!("history-{date}.jsonl"));
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ev) = serde_json::from_str::<HistoryEvent>(trimmed) {
            events.push(ev);
        }
    }
    events
}

struct Accumulator {
    account_id: String,
    account_label: String,
    username: String,
    group_tag: String,
    game_name: String,
    disconnect_count: u32,
    rejoin_count: u32,
    launch_attempts: u32,
    join_success_count: u32,
    fatal_error_count: u32,
    ram_sum: u64,
    ram_samples: u64,
    peak_ram_mb: u64,
    last_status: String,
    last_error: String,
}

pub fn build_daily_report(
    date: &str,
    events: &[HistoryEvent],
    live_accounts: &[AccountSnapshot],
) -> DailyReport {
    let mut map: HashMap<String, Accumulator> = HashMap::new();

    for acc in live_accounts {
        map.insert(
            acc.account_id.clone(),
            Accumulator {
                account_id: acc.account_id.clone(),
                account_label: acc.label.clone(),
                username: acc.username.clone(),
                group_tag: acc.group_tag.clone(),
                game_name: acc.game_name.clone(),
                disconnect_count: 0,
                rejoin_count: 0,
                launch_attempts: 0,
                join_success_count: 0,
                fatal_error_count: 0,
                ram_sum: acc.ram_mb,
                ram_samples: u64::from(acc.ram_mb > 0),
                peak_ram_mb: acc.ram_mb,
                last_status: acc.status.clone(),
                last_error: acc.last_error_message.clone(),
            },
        );
    }

    let mut total_disconnects = 0u32;
    let mut total_rejoins = 0u32;
    let mut total_fatal_errors = 0u32;

    for ev in events {
        let entry = map
            .entry(ev.account_id.clone())
            .or_insert_with(|| Accumulator {
                account_id: ev.account_id.clone(),
                account_label: ev.account_label.clone(),
                username: ev.username.clone(),
                group_tag: ev.group_tag.clone(),
                game_name: ev.game_name.clone(),
                disconnect_count: 0,
                rejoin_count: 0,
                launch_attempts: 0,
                join_success_count: 0,
                fatal_error_count: 0,
                ram_sum: 0,
                ram_samples: 0,
                peak_ram_mb: 0,
                last_status: ev.status.clone(),
                last_error: String::new(),
            });
        if !ev.account_label.is_empty() {
            entry.account_label = ev.account_label.clone();
        }
        if !ev.game_name.is_empty() {
            entry.game_name = ev.game_name.clone();
        }
        entry.last_status = ev.status.clone();
        if ev.ram_mb > 0 {
            entry.ram_sum += ev.ram_mb;
            entry.ram_samples += 1;
            entry.peak_ram_mb = entry.peak_ram_mb.max(ev.ram_mb);
        }
        match ev.event_type.as_str() {
            "DISCONNECT" => {
                entry.disconnect_count += 1;
                total_disconnects += 1;
                if !ev.detail.is_empty() {
                    entry.last_error = ev.detail.clone();
                }
            }
            "REJOIN" => {
                entry.rejoin_count += 1;
                entry.launch_attempts += 1;
                total_rejoins += 1;
            }
            "LAUNCH" => {
                entry.launch_attempts += 1;
            }
            "JOIN_SUCCESS" => {
                entry.join_success_count += 1;
            }
            "FATAL_ERROR" => {
                entry.fatal_error_count += 1;
                total_fatal_errors += 1;
                if !ev.detail.is_empty() {
                    entry.last_error = ev.detail.clone();
                }
            }
            _ => {}
        }
    }

    let live_by_id: HashMap<&str, &AccountSnapshot> = live_accounts
        .iter()
        .map(|a| (a.account_id.as_str(), a))
        .collect();

    let mut accounts: Vec<DailyAccountSummary> = map
        .into_values()
        .map(|a| {
            let avg_ram_mb = if a.ram_samples > 0 {
                a.ram_sum / a.ram_samples
            } else {
                0
            };
            let rate = if a.launch_attempts > 0 {
                compute_join_success_rate(a.launch_attempts, a.join_success_count)
            } else if let Some(live) = live_by_id.get(a.account_id.as_str()) {
                live.join_success_rate_pct
            } else {
                100
            };
            let health_score = if let Some(live) = live_by_id.get(a.account_id.as_str()) {
                live.health_score
            } else {
                compute_health_score(
                    &a.last_status,
                    a.fatal_error_count > 0,
                    a.disconnect_count,
                    a.launch_attempts,
                    a.join_success_count,
                    0,
                    a.peak_ram_mb,
                )
            };
            DailyAccountSummary {
                account_id: a.account_id,
                account_label: a.account_label,
                username: a.username,
                group_tag: a.group_tag,
                game_name: a.game_name,
                disconnect_count: a.disconnect_count,
                rejoin_count: a.rejoin_count,
                launch_attempts: a.launch_attempts,
                join_success_count: a.join_success_count,
                join_success_rate_pct: rate,
                fatal_error_count: a.fatal_error_count,
                avg_ram_mb,
                peak_ram_mb: a.peak_ram_mb,
                last_status: a.last_status,
                last_error: a.last_error,
                health_score,
            }
        })
        .collect();

    accounts.sort_by(|a, b| {
        b.disconnect_count
            .cmp(&a.disconnect_count)
            .then_with(|| b.fatal_error_count.cmp(&a.fatal_error_count))
            .then_with(|| a.account_label.cmp(&b.account_label))
    });

    DailyReport {
        date: date.to_string(),
        generated_at: Local::now().to_rfc3339(),
        total_events: events.len(),
        total_disconnects,
        total_rejoins,
        total_fatal_errors,
        accounts,
    }
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn export_daily_report_csv(report: &DailyReport) -> String {
    let mut out = String::from("\u{FEFF}date,account_id,account_label,username,group_tag,game_name,disconnect_count,rejoin_count,launch_attempts,join_success_count,join_success_rate_pct,fatal_error_count,avg_ram_mb,peak_ram_mb,health_score,last_status,last_error\r\n");
    for row in &report.accounts {
        let fields = [
            csv_escape(&report.date),
            csv_escape(&row.account_id),
            csv_escape(&row.account_label),
            csv_escape(&row.username),
            csv_escape(&row.group_tag),
            csv_escape(&row.game_name),
            row.disconnect_count.to_string(),
            row.rejoin_count.to_string(),
            row.launch_attempts.to_string(),
            row.join_success_count.to_string(),
            row.join_success_rate_pct.to_string(),
            row.fatal_error_count.to_string(),
            row.avg_ram_mb.to_string(),
            row.peak_ram_mb.to_string(),
            row.health_score.to_string(),
            csv_escape(&row.last_status),
            csv_escape(&row.last_error),
        ];
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    }
    out
}

pub fn export_daily_report_json(report: &DailyReport) -> Result<String, String> {
    serde_json::to_string_pretty(report).map_err(|e| e.to_string())
}
