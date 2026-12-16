use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, FontData, FontFamily, Id, Margin, RichText, Rounding, Stroke, Vec2};

use crate::accounts::{normalize_cookie, AccountProfile, AccountStore, AccountWindowRect};
use crate::backup::{
    validate_config_safety, validate_raw_import_file, BackupBundle, ImportValidationReport,
};
use crate::config::{
    export_config_json, import_config_json, parse_target_override, save_config, AppConfig,
    GamePreset, APP_VERSION,
};
use crate::diagnostics::DiagnosticReport;
use crate::i18n::{is_en, status_label, timing_help, tr};
use crate::roblox_api::{GameInfo, QuickLoginSession, RobloxAuthClient, QUICK_LOGIN_CONFIRM_URL};
use crate::telemetry::{advice_for_status, DailyReport, RecoveryActionKind, SafeModeAssessment};
use crate::watchdog::{AccountSnapshot, CookieCheckItem, MultiWatchdogSnapshot, WatchdogController};
use crate::win32::{
    apply_potato_textures, apply_roblox_client_settings, apply_roblox_global_basic_settings,
    is_admin, is_potato_textures_active, list_monitors, open_nvidia_control_panel,
    relaunch_as_admin, restore_potato_textures, restore_roblox_global_basic_settings,
    snap_zone_normalized_rects, MonitorInfo, MultiInstanceGuard,
};
use crate::workspaces::{WorkspaceManager, WorkspaceProfile};

#[path = "ui_panels.rs"]
mod ui_panels;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterMode {
    All,
    Running,
    Idle,
    Attention,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Recent,
    Name,
    Status,
    Health,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountModalTab {
    QuickLogin,
    CookieInfo,
    Policy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    GamesAndRejoin,
    Appearance,
    Alerts,
    Logs,
}

enum BgEvent {
    Toast(String, bool),
    Snapshot(MultiWatchdogSnapshot),
    QuickLoginCreated(Result<QuickLoginSession, String>),
    QuickLoginPolled {
        session_id: String,
        status: String,
        account_name: String,
    },
    QuickLoginExchanged(Result<(AccountProfile, MultiWatchdogSnapshot), String>),
    CookieSaved(Result<(String, MultiWatchdogSnapshot), String>),
    CookiesVerified(Vec<CookieCheckItem>, MultiWatchdogSnapshot),
    PotatoStateRefreshed {
        tex_active: bool,
        toast: Option<(String, bool)>,
    },
    GameLookupResult(bool, Result<GameInfo, String>), // bool: true=wizard, false=settings preset
    DiagnosticsReady(DiagnosticReport),
}

#[derive(Clone)]
pub(super) enum SafeModePendingAction {
    LaunchSelected {
        ids: Vec<String>,
        place_override: String,
        ps_override: String,
    },
    ResumeAll,
    RejoinAll,
    RejoinSelected {
        ids: Vec<String>,
    },
}

#[derive(Clone)]
pub(super) struct SafeModePrompt {
    pub assessment: SafeModeAssessment,
    pub action: SafeModePendingAction,
}

#[derive(Clone)]
pub(super) enum ImportPayload {
    ConfigOnly(AppConfig),
    FullBundle(BackupBundle),
}

#[derive(Clone)]
pub(super) struct PendingImportReview {
    pub filename: String,
    pub payload: ImportPayload,
    pub report: ImportValidationReport,
}

struct ToastItem {
    message: String,
    is_err: bool,
    expires: Instant,
}

struct AccountModalState {
    open: bool,
    editing_id: Option<String>,
    tab: AccountModalTab,
    alias: String,
    group_tag: String,
    enabled: bool,
    cookie_input: String,
    verified_hint: String,
    preset_id: String, // "__custom__" or preset_id
    join_mode: String,
    place_override: String,
    ps_override: String,
    job_id: String,
    disc_grace: String,
    tp_grace: String,
    cooldown: String,
    join_timeout: String,
    max_retries: String,
    periodic_min: String,
    // Quick login
    ql_session: Option<QuickLoginSession>,
    ql_status_text: String,
    ql_error: String,
    ql_last_poll: Instant,
    ql_exchanging: bool,
    error_text: String,
    busy: bool,
}

impl Default for AccountModalState {
    fn default() -> Self {
        Self {
            open: false,
            editing_id: None,
            tab: AccountModalTab::QuickLogin,
            alias: String::new(),
            group_tag: String::new(),
            enabled: true,
            cookie_input: String::new(),
            verified_hint: String::new(),
            preset_id: "__custom__".to_string(),
            join_mode: "auto".to_string(),
            place_override: String::new(),
            ps_override: String::new(),
            job_id: String::new(),
            disc_grace: String::new(),
            tp_grace: String::new(),
            cooldown: String::new(),
            join_timeout: String::new(),
            max_retries: "0".to_string(),
            periodic_min: "0".to_string(),
            ql_session: None,
            ql_status_text: String::new(),
            ql_error: String::new(),
            ql_last_poll: Instant::now(),
            ql_exchanging: false,
            error_text: String::new(),
            busy: false,
        }
    }
}

struct WizardState {
    open: bool,
    step: u8, // 1..=3
    language: String,
    density: String,
    theme: String,
    game_input: String,
    game_info: GameInfo,
    ps_url: String,
    multi_instance: bool,
    lookup_busy: bool,
}

impl WizardState {
    fn from_config(cfg: &AppConfig) -> Self {
        Self {
            open: !cfg.setup_completed,
            step: 1,
            language: cfg.language.clone(),
            density: cfg.view_density.clone(),
            theme: cfg.accent_theme.clone(),
            game_input: cfg.place_id.clone(),
            game_info: GameInfo {
                place_id: cfg.place_id.clone(),
                universe_id: cfg.universe_id.clone(),
                name: cfg.game_name.clone(),
                icon_url: String::new(),
            },
            ps_url: cfg.private_server_url.clone(),
            multi_instance: cfg.enable_multi_instance,
            lookup_busy: false,
        }
    }
}

pub struct RainbloxApp {
    ctrl: Arc<WatchdogController>,
    store: AccountStore,
    auth: RobloxAuthClient,
    multi_guard: Arc<MultiInstanceGuard>,
    config_path: PathBuf,
    cfg: AppConfig,
    cfg_draft: AppConfig,
    snapshot: MultiWatchdogSnapshot,
    monitors: Vec<MonitorInfo>,
    search: String,
    filter: FilterMode,
    game_filter: String,
    group_filter: String,
    status_filter: String,
    only_errors_filter: bool,
    sort: SortMode,
    selected_ids: HashSet<String>,
    target_override: String,
    batch_preset_id: String,
    batch_group_input: String,
    last_idle_poll: Instant,

    // Dashboard & New Feature Modals
    show_dashboard: bool,
    window_rect_drafts: HashMap<String, Option<AccountWindowRect>>,
    window_rect_dirty: bool,
    workspace_mgr: WorkspaceManager,
    workspaces_cache: Vec<WorkspaceProfile>,
    workspace_modal_open: bool,
    ws_new_name: String,
    ws_new_desc: String,
    diag_modal_open: bool,
    diag_busy: bool,
    diag_report: Option<DiagnosticReport>,
    safe_mode_prompt: Option<SafeModePrompt>,
    backup_modal_open: bool,
    backup_password: String,
    backup_use_dpapi: bool,
    backup_include_cookies: bool,
    pending_import_review: Option<PendingImportReview>,
    report_dates: Vec<String>,
    selected_report_date: String,
    cached_daily_report: Option<DailyReport>,
    whats_new_open: bool,
    feedback_category: String,
    feedback_note: String,
    feedback_attach_diag: bool,

    // Settings drawer
    drawer_open: bool,
    drawer_tab: SettingsTab,
    new_preset_input: String,
    new_preset_ps: String,
    new_preset_info: Option<GameInfo>,
    cfg_disc_grace: String,
    cfg_tp_grace: String,
    cfg_cooldown: String,
    cfg_stagger: String,
    cfg_freeze_grace: String,
    cfg_tray_grace: String,
    cfg_join_timeout: String,
    cfg_load_timeout: String,
    cfg_load_stall_grace: String,
    log_filter_account: String,
    batch_cookie_checking: bool,
    potato_tex_active: bool,

    // Modals
    acc_modal: AccountModalState,
    wizard: WizardState,
    confirm_unlock_multi: bool,
    confirm_delete_id: Option<(String, String)>,

    // Background channel & toasts
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
    toasts: Vec<ToastItem>,
}

impl RainbloxApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        ctrl: Arc<WatchdogController>,
        store: AccountStore,
        auth: RobloxAuthClient,
        multi_guard: Arc<MultiInstanceGuard>,
        config_path: PathBuf,
        cfg: AppConfig,
    ) -> Self {
        install_thai_fonts(&cc.egui_ctx);
        apply_style(&cc.egui_ctx, &cfg.accent_theme);

        let snapshot = ctrl.snapshot();
        let monitors = list_monitors();
        let (tx, rx) = mpsc::channel();
        let cfg_disc_grace = cfg.disconnect_grace_sec.to_string();
        let cfg_tp_grace = cfg.teleport_grace_sec.to_string();
        let cfg_cooldown = cfg.relaunch_cooldown_sec.to_string();
        let cfg_stagger = cfg.launch_stagger_sec.to_string();
        let cfg_freeze_grace = cfg.freeze_grace_sec.to_string();
        let cfg_tray_grace = cfg.tray_grace_sec.to_string();
        let cfg_join_timeout = cfg.join_timeout_sec.to_string();
        let cfg_load_timeout = cfg.load_timeout_sec.to_string();
        let cfg_load_stall_grace = cfg.load_stall_grace_sec.to_string();
        let dev_open_tab = std::env::var("RAINBLOX_DEV_OPEN_TAB").ok();
        let (drawer_open, drawer_tab) = match dev_open_tab.as_deref() {
            Some("appearance") => (true, SettingsTab::Appearance),
            Some("settings") => (true, SettingsTab::GamesAndRejoin),
            _ => (false, SettingsTab::GamesAndRejoin),
        };
        let potato_tex_active = is_potato_textures_active(None);
        let base_dir = config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let workspace_mgr = WorkspaceManager::new(base_dir);
        let workspaces_cache = workspace_mgr.list();
        let whats_new_open = cfg.setup_completed && cfg.last_seen_version != APP_VERSION;
        let mut window_rect_drafts = HashMap::new();
        for acc in &snapshot.accounts {
            window_rect_drafts.insert(acc.account_id.clone(), acc.window_rect.clone());
        }

        Self {
            ctrl,
            store,
            auth,
            multi_guard,
            config_path,
            cfg_draft: cfg.clone(),
            wizard: WizardState::from_config(&cfg),
            cfg,
            snapshot,
            monitors,
            search: String::new(),
            filter: FilterMode::All,
            game_filter: String::new(),
            group_filter: String::new(),
            status_filter: String::new(),
            only_errors_filter: false,
            sort: SortMode::Recent,
            selected_ids: HashSet::new(),
            target_override: String::new(),
            batch_preset_id: "__keep__".to_string(),
            batch_group_input: String::new(),
            last_idle_poll: Instant::now(),
            show_dashboard: true,
            window_rect_drafts,
            window_rect_dirty: false,
            workspace_mgr,
            workspaces_cache,
            workspace_modal_open: false,
            ws_new_name: String::new(),
            ws_new_desc: String::new(),
            diag_modal_open: false,
            diag_busy: false,
            diag_report: None,
            safe_mode_prompt: None,
            backup_modal_open: false,
            backup_password: String::new(),
            backup_use_dpapi: false,
            backup_include_cookies: false,
            pending_import_review: None,
            report_dates: Vec::new(),
            selected_report_date: String::new(),
            cached_daily_report: None,
            whats_new_open,
            feedback_category: "Bug Report".to_string(),
            feedback_note: String::new(),
            feedback_attach_diag: true,
            drawer_open,
            drawer_tab,
            new_preset_input: String::new(),
            new_preset_ps: String::new(),
            new_preset_info: None,
            cfg_disc_grace,
            cfg_tp_grace,
            cfg_cooldown,
            cfg_stagger,
            cfg_freeze_grace,
            cfg_tray_grace,
            cfg_join_timeout,
            cfg_load_timeout,
            cfg_load_stall_grace,
            log_filter_account: String::new(),
            batch_cookie_checking: false,
            potato_tex_active,
            acc_modal: AccountModalState::default(),
            confirm_unlock_multi: false,
            confirm_delete_id: None,
            tx,
            rx,
            toasts: Vec::new(),
        }
    }

    fn push_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        if self.toasts.len() >= 3 {
            self.toasts.remove(0);
        }
        self.toasts.push(ToastItem {
            message: msg.into(),
            is_err,
            expires: Instant::now() + Duration::from_secs(3),
        });
    }

    fn sync_draft_numbers(&mut self) {
        self.cfg_disc_grace = self.cfg_draft.disconnect_grace_sec.to_string();
        self.cfg_tp_grace = self.cfg_draft.teleport_grace_sec.to_string();
        self.cfg_cooldown = self.cfg_draft.relaunch_cooldown_sec.to_string();
        self.cfg_stagger = self.cfg_draft.launch_stagger_sec.to_string();
        self.cfg_freeze_grace = self.cfg_draft.freeze_grace_sec.to_string();
        self.cfg_tray_grace = self.cfg_draft.tray_grace_sec.to_string();
        self.cfg_join_timeout = self.cfg_draft.join_timeout_sec.to_string();
        self.cfg_load_timeout = self.cfg_draft.load_timeout_sec.to_string();
        self.cfg_load_stall_grace = self.cfg_draft.load_stall_grace_sec.to_string();
    }

    fn persist_config(&mut self, ctx: &egui::Context, next: AppConfig) {
        match save_config(&self.config_path, &next) {
            Ok(saved) => {
                self.cfg = saved.clone();
                self.cfg_draft = saved.clone();
                self.sync_draft_numbers();
                self.ctrl.update_config(saved.clone());
                apply_style(ctx, &saved.accent_theme);
                self.snapshot = self.ctrl.refresh_now();
            }
            Err(e) => self.push_toast(e, true),
        }
    }

    fn open_add_modal(&mut self, ctx: &egui::Context, tab: AccountModalTab, edit_id: Option<String>) {
        let mut st = AccountModalState::default();
        st.tab = tab;
        st.open = true;
        if let Some(id) = edit_id {
            if let Some(prof) = self.store.load().into_iter().find(|a| a.account_id == id) {
                st.editing_id = Some(prof.account_id.clone());
                st.alias = prof.alias.clone();
                st.group_tag = prof.group_tag.clone();
                st.enabled = prof.enabled;
                st.verified_hint = format!("{} (@{}, ID: {})", prof.label(), prof.username, prof.user_id);
                st.preset_id = if prof.game_preset_id.is_empty() {
                    "__custom__".to_string()
                } else {
                    prof.game_preset_id.clone()
                };
                st.join_mode = prof.join_mode.clone();
                st.place_override = prof.place_id.clone();
                st.ps_override = prof.private_server_url.clone();
                st.job_id = prof.job_id.clone();
                st.disc_grace = prof.disconnect_grace_sec.map(|v| v.to_string()).unwrap_or_default();
                st.tp_grace = prof.teleport_grace_sec.map(|v| v.to_string()).unwrap_or_default();
                st.cooldown = prof.relaunch_cooldown_sec.map(|v| v.to_string()).unwrap_or_default();
                st.join_timeout = prof.join_timeout_sec.map(|v| v.to_string()).unwrap_or_default();
                st.max_retries = prof.max_retries.to_string();
                st.periodic_min = prof.periodic_restart_min.to_string();
            }
        }
        self.acc_modal = st;
        if tab == AccountModalTab::QuickLogin {
            self.start_quick_login(ctx);
        }
    }

    fn start_quick_login(&mut self, ctx: &egui::Context) {
        if let Some(prev) = self.acc_modal.ql_session.take() {
            let auth = self.auth.clone();
            thread::spawn(move || auth.cancel_quick_login(&prev.code, &prev.private_key));
        }
        self.acc_modal.ql_status_text = "Creating 6-digit Quick Login code...".to_string();
        self.acc_modal.ql_error.clear();
        self.acc_modal.ql_exchanging = false;

        let auth = self.auth.clone();
        let tx = self.tx.clone();
        let c = ctx.clone();
        thread::spawn(move || {
            let res = auth.create_quick_login().map_err(|e| e.to_string());
            let _ = tx.send(BgEvent::QuickLoginCreated(res));
            c.request_repaint();
        });
    }

    fn build_policy_tuple(&self) -> (Option<u64>, Option<u64>, Option<u64>, Option<u64>, u32, u32) {
        let parse_opt = |s: &str| s.trim().parse::<u64>().ok().filter(|&v| v >= 1);
        let max_ret = self.acc_modal.max_retries.trim().parse::<u32>().unwrap_or(0);
        let per_min = self.acc_modal.periodic_min.trim().parse::<u32>().unwrap_or(0);
        (
            parse_opt(&self.acc_modal.disc_grace),
            parse_opt(&self.acc_modal.tp_grace),
            parse_opt(&self.acc_modal.cooldown),
            parse_opt(&self.acc_modal.join_timeout),
            max_ret,
            per_min,
        )
    }

    fn move_account_lane(&mut self, account_id: &str, enabled: bool) {
        if !enabled {
            let ctrl = Arc::clone(&self.ctrl);
            let tx = self.tx.clone();
            let id = account_id.to_string();
            thread::spawn(move || {
                match ctrl.kill_account_now(&id) {
                    Ok(snap) => {
                        let _ = tx.send(BgEvent::Snapshot(snap));
                        let _ = tx.send(BgEvent::Toast("Paused & stopped window".to_string(), false));
                    }
                    Err(e) => {
                        let _ = tx.send(BgEvent::Toast(e, true));
                    }
                }
            });
            return;
        }
        let mut list = self.store.load();
        if let Some(a) = list.iter_mut().find(|a| a.account_id == account_id) {
            a.enabled = true;
        }
        if let Err(e) = self.store.save(&list) {
            self.push_toast(e, true);
            return;
        }
        self.snapshot = self.ctrl.reload_accounts_from_store();
        self.push_toast("Moved account to Active lane", false);
    }

    fn set_all_lane_enabled(&mut self, enabled: bool) {
        let mut list = self.store.load();
        for a in &mut list {
            a.enabled = enabled;
        }
        if let Err(e) = self.store.save(&list) {
            self.push_toast(e, true);
            return;
        }
        if !enabled {
            let ctrl = Arc::clone(&self.ctrl);
            let tx = self.tx.clone();
            thread::spawn(move || {
                for acc in list {
                    let _ = ctrl.kill_account_now(&acc.account_id);
                }
                let _ = tx.send(BgEvent::Snapshot(ctrl.reload_accounts_from_store()));
            });
        } else {
            self.snapshot = self.ctrl.reload_accounts_from_store();
        }
    }

    fn process_bg_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                BgEvent::Toast(m, err) => self.push_toast(m, err),
                BgEvent::Snapshot(snap) => self.snapshot = snap,
                BgEvent::QuickLoginCreated(res) => match res {
                    Ok(sess) => {
                        self.acc_modal.ql_status_text = "Waiting for confirmation on roblox.com/crossdevicelogin/ConfirmCode".to_string();
                        self.acc_modal.ql_session = Some(sess);
                        self.acc_modal.ql_last_poll = Instant::now();
                    }
                    Err(e) => {
                        self.acc_modal.ql_error = e;
                        self.acc_modal.ql_status_text = "Failed to generate code".to_string();
                    }
                },
                BgEvent::QuickLoginPolled {
                    session_id,
                    status,
                    account_name,
                } => {
                    let matches = self
                        .acc_modal
                        .ql_session
                        .as_ref()
                        .map(|s| s.code == session_id)
                        .unwrap_or(false);
                    if !matches {
                        continue;
                    }
                    if status == "Validated" && !self.acc_modal.ql_exchanging {
                        self.acc_modal.ql_exchanging = true;
                        self.acc_modal.ql_status_text =
                            format!("Confirmed ({account_name}) — saving encrypted cookie...");
                        if let Some(sess) = self.acc_modal.ql_session.clone() {
                            let auth = self.auth.clone();
                            let store = self.store.clone();
                            let ctrl = Arc::clone(&self.ctrl);
                            let tx = self.tx.clone();
                            let c = ctx.clone();
                            let (dg, tg, cd, jt, mr, pr) = self.build_policy_tuple();
                            let alias = self.acc_modal.alias.trim().to_string();
                            let group_tag = self.acc_modal.group_tag.trim().to_string();
                            let enabled = self.acc_modal.enabled;
                            let preset_id = if self.acc_modal.preset_id == "__custom__" {
                                String::new()
                            } else {
                                self.acc_modal.preset_id.clone()
                            };
                            let join_mode = self.acc_modal.join_mode.clone();
                            let place_ov = self.acc_modal.place_override.trim().to_string();
                            let ps_ov = self.acc_modal.ps_override.trim().to_string();
                            let job_id = self.acc_modal.job_id.trim().to_string();
                            let edit_id = self.acc_modal.editing_id.clone();

                            thread::spawn(move || {
                                let res = (|| {
                                    let (cookie, user) =
                                        auth.exchange_quick_login(&sess.code, &sess.private_key).map_err(|e| e.to_string())?;
                                    let enc = store.encrypt_cookie(&cookie)?;
                                    let existing = store.load().into_iter().find(|a| {
                                        edit_id.as_ref().is_some_and(|eid| &a.account_id == eid)
                                            || a.user_id == user.id
                                    });
                                    let mut prof = existing.unwrap_or_default();
                                    prof.username = user.name;
                                    prof.display_name = user.display_name;
                                    prof.user_id = user.id;
                                    prof.encrypted_cookie = enc;
                                    prof.enabled = enabled;
                                    if !alias.is_empty() {
                                        prof.alias = alias;
                                    }
                                    if !group_tag.is_empty() {
                                        prof.group_tag = group_tag;
                                    }
                                    prof.game_preset_id = preset_id;
                                    prof.join_mode = join_mode;
                                    prof.place_id = place_ov;
                                    prof.private_server_url = ps_ov;
                                    prof.job_id = job_id;
                                    prof.disconnect_grace_sec = dg;
                                    prof.teleport_grace_sec = tg;
                                    prof.relaunch_cooldown_sec = cd;
                                    prof.join_timeout_sec = jt;
                                    prof.max_retries = mr;
                                    prof.periodic_restart_min = pr;
                                    store.upsert(prof.clone())?;
                                    let snap = ctrl.reload_accounts_from_store();
                                    Ok((prof, snap))
                                })();
                                let _ = tx.send(BgEvent::QuickLoginExchanged(res));
                                c.request_repaint();
                            });
                        }
                    } else if status == "Cancelled" || status == "Expired" || status == "Invalid" {
                        self.acc_modal.ql_error = format!("Quick Login code {status}");
                        self.acc_modal.ql_session = None;
                    } else {
                        self.acc_modal.ql_status_text = format!("Status: {status}");
                    }
                }
                BgEvent::QuickLoginExchanged(res) => {
                    self.acc_modal.ql_exchanging = false;
                    match res {
                        Ok((prof, snap)) => {
                            self.snapshot = snap;
                            self.push_toast(format!("Saved account: {}", prof.label()), false);
                            self.acc_modal.open = false;
                            self.acc_modal.ql_session = None;
                        }
                        Err(e) => {
                            self.acc_modal.ql_error = e;
                        }
                    }
                }
                BgEvent::CookieSaved(res) => {
                    self.acc_modal.busy = false;
                    match res {
                        Ok((msg, snap)) => {
                            self.snapshot = snap;
                            self.push_toast(msg, false);
                            self.acc_modal.open = false;
                        }
                        Err(e) => {
                            self.acc_modal.error_text = e;
                        }
                    }
                }
                BgEvent::GameLookupResult(is_wiz, res) => {
                    if is_wiz {
                        self.wizard.lookup_busy = false;
                    }
                    match res {
                        Ok(info) => {
                            if is_wiz {
                                self.wizard.game_info = info;
                            } else {
                                self.new_preset_info = Some(info.clone());
                                self.push_toast(format!("Found game: {}", info.name), false);
                            }
                        }
                        Err(e) => self.push_toast(e, true),
                    }
                }
                BgEvent::CookiesVerified(items, snap) => {
                    self.batch_cookie_checking = false;
                    self.snapshot = snap;
                    let total = items.len();
                    let valid = items.iter().filter(|i| i.valid).count();
                    let auth_bad = items.iter().filter(|i| i.is_auth_error).count();
                    let msg = if crate::i18n::is_en(&self.cfg.language) {
                        format!("Cookies verified: {valid}/{total} valid ({auth_bad} expired)")
                    } else {
                        format!("ตรวจ Cookie แล้ว: ใช้ได้ {valid}/{total} บัญชี (หมดอายุ {auth_bad})")
                    };
                    self.push_toast(msg, auth_bad > 0);
                }
                BgEvent::PotatoStateRefreshed { tex_active, toast } => {
                    self.potato_tex_active = tex_active;
                    if let Some((msg, is_err)) = toast {
                        self.push_toast(msg, is_err);
                    }
                }
                BgEvent::DiagnosticsReady(rep) => {
                    self.diag_busy = false;
                    self.diag_report = Some(rep);
                }
            }
        }
    }

    fn poll_quick_login_if_needed(&mut self, ctx: &egui::Context) {
        if !self.acc_modal.open || self.acc_modal.tab != AccountModalTab::QuickLogin || self.acc_modal.ql_exchanging {
            return;
        }
        let Some(ref sess) = self.acc_modal.ql_session else {
            return;
        };
        if self.acc_modal.ql_last_poll.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.acc_modal.ql_last_poll = Instant::now();
        let code = sess.code.clone();
        let pk = sess.private_key.clone();
        let auth = self.auth.clone();
        let tx = self.tx.clone();
        let c = ctx.clone();
        thread::spawn(move || {
            if let Ok((st, aname, _exp)) = auth.poll_quick_login_status(&code, &pk) {
                let _ = tx.send(BgEvent::QuickLoginPolled {
                    session_id: code,
                    status: st,
                    account_name: aname,
                });
                c.request_repaint();
            }
        });
    }

    fn filtered_accounts(&self) -> (Vec<AccountSnapshot>, usize, usize, usize) {
        let q = self.search.trim().to_ascii_lowercase();
        let mut run_cnt = 0usize;
        let mut idle_cnt = 0usize;
        let mut att_cnt = 0usize;

        for a in &self.snapshot.accounts {
            match categorize(&a.status, a.pid) {
                "running" => run_cnt += 1,
                "attention" => att_cnt += 1,
                _ => idle_cnt += 1,
            }
        }

        let mut list: Vec<AccountSnapshot> = self
            .snapshot
            .accounts
            .iter()
            .filter(|a| {
                if !self.game_filter.is_empty() && a.game_name != self.game_filter {
                    return false;
                }
                if !self.group_filter.is_empty() && a.group_tag != self.group_filter {
                    return false;
                }
                if !self.status_filter.is_empty() && a.status != self.status_filter {
                    return false;
                }
                if self.only_errors_filter
                    && !matches!(
                        a.status.as_str(),
                        "AUTH_ERROR"
                            | "OUTDATED_CLIENT"
                            | "ACCOUNT_RESTRICTED"
                            | "NEED_ADMIN"
                            | "MAX_RETRIES"
                            | "ERROR_DIALOG"
                            | "FROZEN"
                            | "DISCONNECTED"
                            | "TRAY_ONLY"
                            | "HOME_APP"
                            | "NOT_RUNNING"
                            | "RATE_LIMITED"
                            | "OFFLINE"
                    )
                    && a.last_error_message.is_empty()
                {
                    return false;
                }
                if !q.is_empty() {
                    let hay = format!(
                        "{} {} {} {} {} {} {} {} {}",
                        a.label,
                        a.username,
                        a.user_id,
                        a.place_id,
                        a.game_name,
                        a.group_tag,
                        a.status,
                        a.last_event,
                        a.last_error_message
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&q) {
                        return false;
                    }
                }
                match self.filter {
                    FilterMode::All => true,
                    FilterMode::Running => categorize(&a.status, a.pid) == "running",
                    FilterMode::Idle => categorize(&a.status, a.pid) == "idle",
                    FilterMode::Attention => categorize(&a.status, a.pid) == "attention",
                }
            })
            .cloned()
            .collect();

        match self.sort {
            SortMode::Recent => list.sort_by(|a, b| b.last_used_at.total_cmp(&a.last_used_at)),
            SortMode::Name => list.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase())),
            SortMode::Status => list.sort_by(|a, b| a.status.cmp(&b.status)),
            SortMode::Health => list.sort_by(|a, b| a.health_score.cmp(&b.health_score)),
        }

        (list, run_cnt, idle_cnt, att_cnt)
    }
}

impl eframe::App for RainbloxApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_bg_events(ctx);
        self.poll_quick_login_if_needed(ctx);
        self.toasts.retain(|t| t.expires > Instant::now());

        if self.snapshot.running {
            self.snapshot = self.ctrl.snapshot();
        } else if self.last_idle_poll.elapsed() >= Duration::from_secs(2) {
            self.last_idle_poll = Instant::now();
            let ctrl = Arc::clone(&self.ctrl);
            let tx = self.tx.clone();
            let c = ctx.clone();
            thread::spawn(move || {
                ctrl.poll_idle_once();
                let _ = tx.send(BgEvent::Snapshot(ctrl.snapshot()));
                c.request_repaint();
            });
        }
        ctx.request_repaint_after(Duration::from_millis(450));

        let lang = &self.cfg.language.clone();
        let strings = tr(lang);
        let accent = accent_color(&self.cfg.accent_theme);

        // Top Bar
        egui::TopBottomPanel::top("rainblox_header")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(14, 17, 24))
                    .inner_margin(Margin::symmetric(16.0, 12.0)),
            )
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom() + 12.0,
                    Stroke::new(1.0_f32, Color32::from_rgb(31, 38, 54)),
                );
                ui.horizontal(|ui| {
                    paint_brand_emblem(ui, accent);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(strings.app_title).size(18.0).strong().color(Color32::WHITE));
                            badge(ui, &self.snapshot.accounts.len().to_string(), Color32::from_rgb(30, 37, 52), Color32::from_rgb(203, 213, 225));
                        });
                        ui.label(RichText::new(strings.app_subtitle).size(11.5).color(Color32::from_rgb(148, 163, 184)));
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(primary_btn(strings.add_account)).clicked() {
                            self.open_add_modal(ctx, AccountModalTab::QuickLogin, None);
                        }
                        let refresh_lbl = if crate::i18n::is_en(lang) { "Refresh" } else { "รีเฟรช" };
                        if ui.add(egui::Button::new(refresh_lbl).rounding(Rounding::same(8.0))).clicked() {
                            let ctrl = Arc::clone(&self.ctrl);
                            let tx = self.tx.clone();
                            let c = ctx.clone();
                            thread::spawn(move || {
                                let _ = tx.send(BgEvent::Snapshot(ctrl.refresh_now()));
                                let _ = tx.send(BgEvent::Toast("Refreshed".to_string(), false));
                                c.request_repaint();
                            });
                        }

                        if ui
                            .add_enabled(
                                !self.batch_cookie_checking,
                                egui::Button::new(strings.verify_cookies).rounding(Rounding::same(8.0)),
                            )
                            .clicked()
                        {
                            self.batch_cookie_checking = true;
                            let ctrl = Arc::clone(&self.ctrl);
                            let tx = self.tx.clone();
                            let c = ctx.clone();
                            thread::spawn(move || {
                                let items = ctrl.verify_all_cookies();
                                let snap = ctrl.snapshot();
                                let _ = tx.send(BgEvent::CookiesVerified(items, snap));
                                c.request_repaint();
                            });
                        }

                        // Auto-Rejoin toggle pill
                        let rejoin_on = self.snapshot.running;
                        let r_fill = if rejoin_on { accent } else { Color32::from_rgb(24, 29, 40) };
                        let r_dot = if rejoin_on { Color32::from_rgb(10, 14, 20) } else { Color32::from_rgb(148, 163, 184) };
                        let r_txt = if rejoin_on { Color32::from_rgb(9, 11, 15) } else { Color32::from_rgb(226, 232, 240) };
                        let r_stroke = if rejoin_on {
                            Stroke::new(1.0_f32, accent)
                        } else {
                            Stroke::new(1.0_f32, Color32::from_rgb(46, 54, 70))
                        };
                        let r_label = if rejoin_on { strings.auto_rejoin_on } else { strings.auto_rejoin_off };
                        if pill_status_btn(ui, r_dot, r_label, r_fill, r_txt, r_stroke).clicked() {
                            if rejoin_on {
                                self.ctrl.stop();
                                self.snapshot = self.ctrl.snapshot();
                                self.push_toast("Stopped Auto-Rejoin Watchdog", false);
                            } else {
                                self.ctrl.start();
                                self.snapshot = self.ctrl.snapshot();
                                self.push_toast("Started Auto-Rejoin Watchdog", false);
                            }
                        }

                        // Pause All / Resume All global Watchdog suspension
                        let en_lang = is_en(lang);
                        let is_paused_all = self.snapshot.paused_all;
                        let pr_lbl = if is_paused_all {
                            if en_lang { "Resume All" } else { "Resume All (เดินต่อ)" }
                        } else if en_lang {
                            "Pause All"
                        } else {
                            "Pause All (พักรีจอยน์)"
                        };
                        let pr_btn = if is_paused_all {
                            egui::Button::new(RichText::new(pr_lbl).strong().color(Color32::BLACK))
                                .fill(Color32::from_rgb(251, 191, 36))
                                .rounding(Rounding::same(8.0))
                        } else {
                            egui::Button::new(pr_lbl).rounding(Rounding::same(8.0))
                        };
                        if ui.add(pr_btn).clicked() {
                            if is_paused_all {
                                let enabled_cnt = self.snapshot.accounts.iter().filter(|a| a.enabled).count();
                                self.trigger_safe_mode_or_run(
                                    ctx,
                                    enabled_cnt,
                                    SafeModePendingAction::ResumeAll,
                                );
                            } else {
                                self.snapshot = self.ctrl.pause_all();
                                self.push_toast("Paused all Auto-Rejoin timers", false);
                            }
                        }

                        // Workspace switcher button
                        let ws_lbl = if self.cfg.active_workspace.is_empty() {
                            if en_lang { "Workspace" } else { "Workspace" }.to_string()
                        } else {
                            format!("WS: {}", self.cfg.active_workspace)
                        };
                        if ui.add(egui::Button::new(ws_lbl).rounding(Rounding::same(8.0))).clicked() {
                            self.reload_workspaces();
                            self.workspace_modal_open = true;
                        }

                        // Diagnose button
                        let diag_lbl = if en_lang { "Diagnose" } else { "ตรวจระบบ" };
                        if ui.add(egui::Button::new(diag_lbl).rounding(Rounding::same(8.0))).clicked() {
                            self.diag_modal_open = true;
                            self.trigger_diagnostics(ctx);
                        }

                        // Multi-instance pill
                        let multi_st = self.snapshot.multi_lock_status.as_str();
                        let (m_bg, m_fg, m_border) = match multi_st {
                            "ACTIVE" | "SHARED" => (
                                tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.16),
                                accent,
                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 110),
                            ),
                            "BLOCKED" => (
                                Color32::from_rgb(65, 25, 25),
                                Color32::from_rgb(248, 113, 113),
                                Color32::from_rgb(153, 45, 45),
                            ),
                            _ => (
                                Color32::from_rgb(24, 29, 40),
                                Color32::LIGHT_GRAY,
                                Color32::from_rgb(46, 54, 70),
                            ),
                        };
                        if pill_status_btn(
                            ui,
                            m_fg,
                            &format!("{} ({})", strings.multi_instance, multi_st),
                            m_bg,
                            m_fg,
                            Stroke::new(1.0_f32, m_border),
                        )
                        .clicked()
                        {
                            if multi_st == "BLOCKED" {
                                self.confirm_unlock_multi = true;
                            } else if multi_st == "DISABLED" {
                                let (st, _) = self.multi_guard.acquire();
                                self.cfg_draft.enable_multi_instance = true;
                                self.persist_config(ctx, self.cfg_draft.clone());
                                self.push_toast(format!("Multi-instance: {st}"), false);
                            } else {
                                self.multi_guard.release();
                                self.cfg_draft.enable_multi_instance = false;
                                self.persist_config(ctx, self.cfg_draft.clone());
                                self.push_toast("Multi-instance paused", false);
                            }
                        }
                    });
                });
            });

        // Bottom Footer
        egui::TopBottomPanel::bottom("rainblox_footer")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(13, 16, 23))
                    .inner_margin(Margin::symmetric(16.0, 9.0)),
            )
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                ui.painter().hline(
                    rect.x_range(),
                    rect.top() - 9.0,
                    Stroke::new(1.0_f32, Color32::from_rgb(30, 35, 48)),
                );
                ui.horizontal(|ui| {
                    let active_running = self.snapshot.accounts.iter().filter(|a| categorize(&a.status, a.pid) == "running").count();
                    paint_dot(ui, accent, 4.0);
                    ui.label(RichText::new(format!("{} {active_running}", strings.running_count)).size(12.0));
                    ui.label(RichText::new("|").size(11.0).color(Color32::from_rgb(65, 74, 92)));
                    let r_msg = if self.snapshot.running { strings.footer_rejoin_on } else { strings.footer_rejoin_off };
                    ui.label(RichText::new(r_msg).size(12.0).color(if self.snapshot.running { accent } else { Color32::from_rgb(148, 163, 184) }));
                    if !self.snapshot.player_exe.is_empty() {
                        if let Some(ver) = PathBuf::from(&self.snapshot.player_exe).parent().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().to_string()) {
                            ui.label(RichText::new("|").size(11.0).color(Color32::from_rgb(65, 74, 92)));
                            ui.label(RichText::new(ver).size(11.5).color(Color32::from_rgb(120, 130, 145)));
                        }
                    }
                    ui.label(RichText::new("|").size(11.0).color(Color32::from_rgb(65, 74, 92)));
                    ui.label(
                        RichText::new(format!(
                            "RAM {} MB (Free {:.1} GB)",
                            self.snapshot.total_roblox_ram_mb,
                            self.snapshot.system_resources.avail_ram_mb as f32 / 1024.0
                        ))
                        .size(11.5)
                        .color(Color32::from_rgb(148, 163, 184)),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let adm = is_admin();
                        badge(
                            ui,
                            if adm { "ADMIN" } else { "STANDARD" },
                            if adm { Color32::from_rgb(20, 50, 35) } else { Color32::from_rgb(55, 45, 20) },
                            if adm { accent } else { Color32::from_rgb(251, 191, 36) },
                        );
                        if ui.small_button(format!("v{APP_VERSION} • What's New")).clicked() {
                            self.whats_new_open = true;
                        }
                        if ui.button(strings.settings_tab).clicked() {
                            self.drawer_open = true;
                            self.drawer_tab = SettingsTab::GamesAndRejoin;
                        }
                        if ui.button(strings.appearance_tab).clicked() {
                            self.monitors = list_monitors();
                            self.drawer_open = true;
                            self.drawer_tab = SettingsTab::Appearance;
                        }
                        if ui.button(strings.logs_tab).clicked() {
                            self.drawer_open = true;
                            self.drawer_tab = SettingsTab::Logs;
                        }
                    });
                });
            });

        // Side Settings Panel
        if self.drawer_open {
            egui::SidePanel::right("settings_drawer")
                .default_width(450.0)
                .min_width(370.0)
                .frame(egui::Frame::none().fill(Color32::from_rgb(18, 20, 27)).inner_margin(Margin::same(14.0)))
                .show(ctx, |ui| {
                    self.render_settings_drawer(ui, ctx, accent);
                });
        }

        // Main Central Panel (Dashboard + Search + Filters + Split Board)
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::from_rgb(10, 12, 17)).inner_margin(Margin::symmetric(16.0, 12.0)))
            .show(ctx, |ui| {
                self.render_dashboard_panel(ui, ctx, accent);
                ui.add_space(8.0);

                let (filtered, run_c, idle_c, att_c) = self.filtered_accounts();
                let total_c = self.snapshot.accounts.len();
                let en = is_en(&self.cfg.language);

                // Row 1: Search + Filter pills + Game/Group/Status/Errors + Sort
                ui.horizontal_wrapped(|ui| {
                    egui::Frame::none()
                        .fill(Color32::from_rgb(17, 21, 32))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 53, 73)))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(8.0, 4.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                paint_search_icon(ui, Color32::from_rgb(110, 122, 144));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.search)
                                        .hint_text(strings.search_hint)
                                        .frame(false)
                                        .desired_width(175.0),
                                );
                                if !self.search.is_empty() && ui.small_button("X").clicked() {
                                    self.search.clear();
                                }
                            });
                        });
                    ui.add_space(2.0);

                    egui::Frame::none()
                        .fill(Color32::from_rgb(16, 20, 30))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(37, 45, 63)))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(4.0, 3.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for (mode, lbl) in [
                                    (FilterMode::All, format!("{} {total_c}", strings.filter_all)),
                                    (FilterMode::Running, format!("{} {run_c}", strings.filter_running)),
                                    (FilterMode::Idle, format!("{} {idle_c}", strings.filter_idle)),
                                    (FilterMode::Attention, format!("{} {att_c}", strings.filter_attention)),
                                ] {
                                    let sel = self.filter == mode;
                                    if filter_tab_btn(ui, &lbl, sel, accent).clicked() {
                                        self.filter = mode;
                                    }
                                }
                            });
                        });

                    let mut games: BTreeSet<String> = BTreeSet::new();
                    let mut groups: BTreeSet<String> = BTreeSet::new();
                    let mut statuses: BTreeSet<String> = BTreeSet::new();
                    for a in &self.snapshot.accounts {
                        if !a.game_name.is_empty() {
                            games.insert(a.game_name.clone());
                        }
                        if !a.group_tag.is_empty() {
                            groups.insert(a.group_tag.clone());
                        }
                        statuses.insert(a.status.clone());
                    }

                    let game_txt = if self.game_filter.is_empty() {
                        if en { "All Games" } else { "ทุกเกม" }.to_string()
                    } else {
                        self.game_filter.clone()
                    };
                    egui::ComboBox::from_id_salt("game_combo")
                        .selected_text(game_txt)
                        .width(115.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.game_filter,
                                String::new(),
                                if en { "All Games" } else { "ทุกเกม" },
                            );
                            for g in games {
                                ui.selectable_value(&mut self.game_filter, g.clone(), g);
                            }
                        });

                    let grp_txt = if self.group_filter.is_empty() {
                        strings.all_groups.to_string()
                    } else {
                        self.group_filter.clone()
                    };
                    egui::ComboBox::from_id_salt("group_combo")
                        .selected_text(grp_txt)
                        .width(105.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.group_filter, String::new(), strings.all_groups);
                            for g in groups {
                                ui.selectable_value(&mut self.group_filter, g.clone(), g);
                            }
                        });

                    let st_txt = if self.status_filter.is_empty() {
                        if en { "All Status" } else { "ทุกสถานะ" }.to_string()
                    } else {
                        status_label(&self.cfg.language, &self.status_filter).to_string()
                    };
                    egui::ComboBox::from_id_salt("status_filter_combo")
                        .selected_text(st_txt)
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.status_filter,
                                String::new(),
                                if en { "All Status" } else { "ทุกสถานะ" },
                            );
                            for st in statuses {
                                let lbl = status_label(&self.cfg.language, &st);
                                ui.selectable_value(&mut self.status_filter, st.clone(), lbl);
                            }
                        });

                    ui.checkbox(
                        &mut self.only_errors_filter,
                        if en { "Errors Only" } else { "เฉพาะ Error" },
                    );

                    let sort_lbl = match self.sort {
                        SortMode::Recent => strings.sort_recent,
                        SortMode::Name => strings.sort_name,
                        SortMode::Status => strings.sort_status,
                        SortMode::Health => {
                            if en { "Health (Low->High)" } else { "สุขภาพ (ต่ำ->สูง)" }
                        }
                    };
                    egui::ComboBox::from_id_salt("sort_combo")
                        .selected_text(sort_lbl)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.sort, SortMode::Recent, strings.sort_recent);
                            ui.selectable_value(&mut self.sort, SortMode::Name, strings.sort_name);
                            ui.selectable_value(&mut self.sort, SortMode::Status, strings.sort_status);
                            ui.selectable_value(
                                &mut self.sort,
                                SortMode::Health,
                                if en { "Health (Low->High)" } else { "สุขภาพ (ต่ำ->สูง)" },
                            );
                        });

                    if !self.search.is_empty()
                        || !self.game_filter.is_empty()
                        || !self.group_filter.is_empty()
                        || !self.status_filter.is_empty()
                        || self.only_errors_filter
                        || self.filter != FilterMode::All
                    {
                        if ui.small_button(if en { "Reset Filters" } else { "ล้างตัวกรอง" }).clicked() {
                            self.search.clear();
                            self.game_filter.clear();
                            self.group_filter.clear();
                            self.status_filter.clear();
                            self.only_errors_filter = false;
                            self.filter = FilterMode::All;
                        }
                    }
                });

                ui.add_space(8.0);

                // Row 2: Queue Selection + Target Override + Launch Selected + Tile Windows
                ui.horizontal(|ui| {
                    let all_visible_selected = !filtered.is_empty() && filtered.iter().all(|a| self.selected_ids.contains(&a.account_id));
                    let mut chk = all_visible_selected;
                    let sel_count = self.selected_ids.len();
                    let chk_label = if sel_count > 0 {
                        format!("{} ({sel_count})", strings.select_queue)
                    } else {
                        strings.select_queue.to_string()
                    };
                    if ui.checkbox(&mut chk, chk_label).changed() {
                        if chk {
                            for a in &filtered {
                                self.selected_ids.insert(a.account_id.clone());
                            }
                        } else {
                            for a in &filtered {
                                self.selected_ids.remove(&a.account_id);
                            }
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_text_btn(
                            ui,
                            "grid",
                            strings.tile_windows,
                            Color32::from_rgb(23, 28, 41),
                            Color32::from_rgb(226, 232, 240),
                            Stroke::new(1.0_f32, Color32::from_rgb(44, 53, 73)),
                            false,
                        )
                        .clicked()
                        {
                            let ctrl = Arc::clone(&self.ctrl);
                            let tx = self.tx.clone();
                            let c = ctx.clone();
                            thread::spawn(move || {
                                let n = ctrl.tile_windows_now();
                                let _ = tx.send(BgEvent::Toast(format!("Arranged {n} Roblox windows"), false));
                                c.request_repaint();
                            });
                        }
                        let launch_lbl = if sel_count > 0 {
                            format!("{} ({sel_count})", strings.launch_selected)
                        } else {
                            strings.launch_selected.to_string()
                        };
                        let launch_btn = if sel_count > 0 {
                            egui::Button::new(RichText::new(launch_lbl).strong().color(Color32::BLACK)).fill(accent)
                        } else {
                            egui::Button::new(launch_lbl)
                        };
                        if ui.add_enabled(sel_count > 0, launch_btn).clicked() {
                            let ids: Vec<String> = self.selected_ids.iter().cloned().collect();
                            let raw_ov = self.target_override.clone();
                            let fallback = self.cfg.place_id.clone();
                            match parse_target_override(&raw_ov, &fallback) {
                                Ok((p_ov, ps_ov)) => {
                                    let p_send = if raw_ov.trim().is_empty() { String::new() } else { p_ov };
                                    let req_cnt = ids.len();
                                    self.trigger_safe_mode_or_run(
                                        ctx,
                                        req_cnt,
                                        SafeModePendingAction::LaunchSelected {
                                            ids,
                                            place_override: p_send,
                                            ps_override: ps_ov,
                                        },
                                    );
                                }
                                Err(e) => self.push_toast(e, true),
                            }
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut self.target_override)
                                .hint_text(strings.target_hint)
                                .desired_width(240.0)
                                .margin(Vec2::new(8.0, 5.0)),
                        );
                    });
                });

                // Batch Action Bar (when >= 1 account selected)
                if !self.selected_ids.is_empty() {
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(tint_dark(Color32::from_rgb(17, 21, 32), accent, 0.08))
                        .stroke(Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 85),
                        ))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(10.0, 6.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let sel_ids: Vec<String> = self.selected_ids.iter().cloned().collect();
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(if en {
                                        format!("Batch ({}):", sel_ids.len())
                                    } else {
                                        format!("ทำงานเป็นชุด ({} บัญชี):", sel_ids.len())
                                    })
                                    .strong()
                                    .size(12.0)
                                    .color(accent),
                                );
                                if ui.small_button(if en { "Rejoin Selected" } else { "รีจอยน์ที่เลือก" }).clicked() {
                                    let req_cnt = sel_ids.len();
                                    self.trigger_safe_mode_or_run(
                                        ctx,
                                        req_cnt,
                                        SafeModePendingAction::RejoinSelected { ids: sel_ids.clone() },
                                    );
                                }
                                if ui.small_button(if en { "Activate" } else { "เปิดใช้งาน" }).clicked() {
                                    self.snapshot = self.ctrl.resume_accounts(&sel_ids);
                                    self.push_toast(format!("Activated {} account(s)", sel_ids.len()), false);
                                }
                                if ui.small_button(if en { "Pause" } else { "พักใช้งาน" }).clicked() {
                                    self.snapshot = self.ctrl.pause_accounts(&sel_ids, false);
                                    self.push_toast(format!("Paused {} account(s)", sel_ids.len()), false);
                                }
                                if ui.small_button(if en { "Stop & Close" } else { "ปิดจอ & พัก" }).clicked() {
                                    let ctrl = Arc::clone(&self.ctrl);
                                    let tx = self.tx.clone();
                                    let c = ctx.clone();
                                    let ids_c = sel_ids.clone();
                                    thread::spawn(move || {
                                        let snap = ctrl.pause_accounts(&ids_c, true);
                                        let _ = tx.send(BgEvent::Snapshot(snap));
                                        let _ = tx.send(BgEvent::Toast(format!("Stopped {} account(s)", ids_c.len()), false));
                                        c.request_repaint();
                                    });
                                }

                                let preset_lbl = if self.batch_preset_id == "__keep__" {
                                    if en { "Assign Game..." } else { "ตั้งเกมให้ชุดนี้..." }.to_string()
                                } else {
                                    self.cfg
                                        .game_presets
                                        .iter()
                                        .find(|p| p.preset_id == self.batch_preset_id)
                                        .map(|p| p.name.clone())
                                        .unwrap_or_else(|| "Custom".to_string())
                                };
                                egui::ComboBox::from_id_salt("batch_game_combo")
                                    .selected_text(preset_lbl)
                                    .width(120.0)
                                    .show_ui(ui, |ui| {
                                        for p in &self.cfg.game_presets {
                                            ui.selectable_value(
                                                &mut self.batch_preset_id,
                                                p.preset_id.clone(),
                                                format!("{} ({})", p.name, p.place_id),
                                            );
                                        }
                                    });
                                if self.batch_preset_id != "__keep__"
                                    && ui.small_button(if en { "Set Game" } else { "ใช้เกมนี้" }).clicked()
                                {
                                    let mut list = self.store.load();
                                    for a in &mut list {
                                        if sel_ids.contains(&a.account_id) {
                                            a.game_preset_id = self.batch_preset_id.clone();
                                            a.place_id.clear();
                                        }
                                    }
                                    let _ = self.store.save(&list);
                                    self.snapshot = self.ctrl.reload_accounts_from_store();
                                    self.push_toast("Assigned game to selected accounts", false);
                                }

                                ui.add(
                                    egui::TextEdit::singleline(&mut self.batch_group_input)
                                        .hint_text(if en { "Group tag" } else { "กลุ่ม" })
                                        .desired_width(80.0),
                                );
                                if ui.small_button(if en { "Set Group" } else { "ตั้งกลุ่ม" }).clicked() {
                                    let mut list = self.store.load();
                                    let tag = self.batch_group_input.trim().to_string();
                                    for a in &mut list {
                                        if sel_ids.contains(&a.account_id) {
                                            a.group_tag = tag.clone();
                                        }
                                    }
                                    let _ = self.store.save(&list);
                                    self.snapshot = self.ctrl.reload_accounts_from_store();
                                    self.push_toast("Updated group tag for selected accounts", false);
                                }

                                if ui.small_button(if en { "Clear" } else { "ล้างเลือก" }).clicked() {
                                    self.selected_ids.clear();
                                }
                            });
                        });
                }

                ui.add_space(10.0);

                // Empty State
                if self.snapshot.accounts.is_empty() {
                    ui.centered_and_justified(|ui| {
                        egui::Frame::none()
                            .fill(Color32::from_rgb(16, 18, 24))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(35, 40, 52)))
                            .rounding(Rounding::same(12.0))
                            .inner_margin(Margin::same(28.0))
                            .show(ui, |ui| {
                                ui.set_max_width(480.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(RichText::new(strings.empty_title).size(17.0).strong().color(Color32::WHITE));
                                    ui.add_space(6.0);
                                    ui.label(RichText::new(strings.empty_desc).color(Color32::from_rgb(156, 163, 175)));
                                    ui.add_space(14.0);
                                    ui.horizontal(|ui| {
                                        if ui.add(primary_btn(strings.add_account)).clicked() {
                                            self.open_add_modal(ctx, AccountModalTab::QuickLogin, None);
                                        }
                                        if ui.button(strings.run_wizard).clicked() {
                                            self.wizard = WizardState::from_config(&self.cfg);
                                            self.wizard.open = true;
                                        }
                                    });
                                });
                            });
                    });
                    return;
                }

                // Split 2-Column Board (Paused | Active) with exact 50/50 split & native drag-and-drop
                let board_h = ui.available_height().max(220.0);
                let lane_inner_h = (board_h - 28.0).max(180.0);

                let inactive_items: Vec<AccountSnapshot> = filtered.iter().filter(|a| !a.enabled).cloned().collect();
                let active_items: Vec<AccountSnapshot> = filtered.iter().filter(|a| a.enabled).cloned().collect();

                let mut pending_move: Option<(String, bool)> = None;
                let mut pending_launch: Option<String> = None;
                let mut pending_kill: Option<String> = None;
                let mut pending_focus: Option<String> = None;
                let mut pending_edit: Option<(String, AccountModalTab)> = None;
                let mut pending_delete: Option<(String, String)> = None;
                let mut pending_game_switch: Option<(String, String)> = None;
                let mut pending_recovery: Option<(String, RecoveryActionKind)> = None;
                let mut enable_all_clicked = false;
                let mut disable_all_clicked = false;

                ui.columns(2, |cols| {
                    // Left Lane: Inactive / Paused
                    let dropped_to_inactive = lane_drop_zone(
                        &mut cols[0],
                        Color32::from_rgb(14, 17, 24),
                        Stroke::new(1.0_f32, Color32::from_rgb(38, 44, 58)),
                        Color32::from_rgb(20, 26, 36),
                        Stroke::new(1.5_f32, Color32::from_rgb(148, 163, 184)),
                        |ui| {
                            ui.set_width(ui.available_width());
                            ui.set_min_height(lane_inner_h);
                            ui.set_max_height(lane_inner_h);
                            ui.horizontal(|ui| {
                                paint_dot(ui, Color32::from_rgb(148, 163, 184), 4.5);
                                ui.label(RichText::new(strings.lane_inactive).strong().size(14.5).color(Color32::WHITE));
                                badge(
                                    ui,
                                    &inactive_items.len().to_string(),
                                    Color32::from_rgb(30, 35, 46),
                                    Color32::LIGHT_GRAY,
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if !inactive_items.is_empty() && ui.small_button(strings.enable_all).clicked() {
                                        enable_all_clicked = true;
                                    }
                                });
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(strings.lane_inactive_sub)
                                        .size(11.5)
                                        .color(Color32::from_rgb(135, 145, 162)),
                                )
                                .wrap(),
                            );
                            ui.add_space(4.0);
                            ui.separator();
                            ui.add_space(6.0);

                            let scroll_h = (ui.available_height() - 2.0).max(100.0);
                            egui::ScrollArea::vertical()
                                .id_salt("scroll_inactive")
                                .max_height(scroll_h)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    if inactive_items.is_empty() {
                                        empty_lane_hint(ui, strings.lane_inactive_sub);
                                    } else {
                                        for acc in &inactive_items {
                                            self.render_account_card(
                                                ui,
                                                acc,
                                                accent,
                                                &mut pending_move,
                                                &mut pending_launch,
                                                &mut pending_kill,
                                                &mut pending_focus,
                                                &mut pending_edit,
                                                &mut pending_delete,
                                                &mut pending_game_switch,
                                                &mut pending_recovery,
                                            );
                                            ui.add_space(8.0);
                                        }
                                    }
                                });
                        },
                    );
                    if let Some(dragged_id) = dropped_to_inactive {
                        if self
                            .snapshot
                            .accounts
                            .iter()
                            .any(|a| a.account_id == *dragged_id && a.enabled)
                        {
                            pending_move = Some(((*dragged_id).clone(), false));
                        }
                    }

                    // Right Lane: Active
                    let active_bg = tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.05);
                    let active_hover = tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.12);
                    let active_badge_bg = tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.18);
                    let dropped_to_active = lane_drop_zone(
                        &mut cols[1],
                        active_bg,
                        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 105)),
                        active_hover,
                        Stroke::new(1.5_f32, accent),
                        |ui| {
                            ui.set_width(ui.available_width());
                            ui.set_min_height(lane_inner_h);
                            ui.set_max_height(lane_inner_h);
                            ui.horizontal(|ui| {
                                paint_dot(ui, accent, 4.5);
                                ui.label(RichText::new(strings.lane_active).strong().size(14.5).color(Color32::WHITE));
                                badge(
                                    ui,
                                    &active_items.len().to_string(),
                                    active_badge_bg,
                                    accent,
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if !active_items.is_empty() && ui.small_button(strings.disable_all).clicked() {
                                        disable_all_clicked = true;
                                    }
                                });
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(strings.lane_active_sub)
                                        .size(11.5)
                                        .color(Color32::from_rgb(135, 152, 148)),
                                )
                                .wrap(),
                            );
                            ui.add_space(4.0);
                            ui.separator();
                            ui.add_space(6.0);

                            let scroll_h = (ui.available_height() - 2.0).max(100.0);
                            egui::ScrollArea::vertical()
                                .id_salt("scroll_active")
                                .max_height(scroll_h)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    if active_items.is_empty() {
                                        empty_lane_hint(ui, strings.lane_active_sub);
                                    } else {
                                        for acc in &active_items {
                                            self.render_account_card(
                                                ui,
                                                acc,
                                                accent,
                                                &mut pending_move,
                                                &mut pending_launch,
                                                &mut pending_kill,
                                                &mut pending_focus,
                                                &mut pending_edit,
                                                &mut pending_delete,
                                                &mut pending_game_switch,
                                                &mut pending_recovery,
                                            );
                                            ui.add_space(8.0);
                                        }
                                    }
                                });
                        },
                    );
                    if let Some(dragged_id) = dropped_to_active {
                        if self
                            .snapshot
                            .accounts
                            .iter()
                            .any(|a| a.account_id == *dragged_id && !a.enabled)
                        {
                            pending_move = Some(((*dragged_id).clone(), true));
                        }
                    }
                });

                if enable_all_clicked {
                    self.set_all_lane_enabled(true);
                } else if disable_all_clicked {
                    self.set_all_lane_enabled(false);
                } else if let Some((id, en)) = pending_move {
                    self.move_account_lane(&id, en);
                }
                if let Some((id, preset_id)) = pending_game_switch {
                    let mut list = self.store.load();
                    if let Some(a) = list.iter_mut().find(|a| a.account_id == id) {
                        a.game_preset_id = if preset_id == "__custom__" { String::new() } else { preset_id };
                        if !a.game_preset_id.is_empty() {
                            a.place_id.clear();
                        }
                    }
                    let _ = self.store.save(&list);
                    self.snapshot = self.ctrl.reload_accounts_from_store();
                    self.push_toast("Updated account target game", false);
                }
                if let Some(id) = pending_launch {
                    let ctrl = Arc::clone(&self.ctrl);
                    let tx = self.tx.clone();
                    let c = ctx.clone();
                    thread::spawn(move || {
                        match ctrl.launch_account_now(&id, "", "") {
                            Ok(snap) => {
                                let _ = tx.send(BgEvent::Snapshot(snap));
                                let _ = tx.send(BgEvent::Toast("Launched Roblox window".to_string(), false));
                            }
                            Err(e) => {
                                let _ = tx.send(BgEvent::Snapshot(ctrl.snapshot()));
                                let _ = tx.send(BgEvent::Toast(e, true));
                            }
                        }
                        c.request_repaint();
                    });
                }
                if let Some(id) = pending_kill {
                    let ctrl = Arc::clone(&self.ctrl);
                    let tx = self.tx.clone();
                    let c = ctx.clone();
                    thread::spawn(move || {
                        match ctrl.kill_account_now(&id) {
                            Ok(snap) => {
                                let _ = tx.send(BgEvent::Snapshot(snap));
                                let _ = tx.send(BgEvent::Toast("Closed window & paused account".to_string(), false));
                            }
                            Err(e) => {
                                let _ = tx.send(BgEvent::Toast(e, true));
                            }
                        }
                        c.request_repaint();
                    });
                }
                if let Some(id) = pending_focus {
                    if let Err(e) = self.ctrl.focus_account_window(&id) {
                        self.push_toast(e, true);
                    }
                }
                if let Some((id, tab)) = pending_edit {
                    self.open_add_modal(ctx, tab, Some(id));
                }
                if let Some((id, lbl)) = pending_delete {
                    self.confirm_delete_id = Some((id, lbl));
                }
                if let Some((id, kind)) = pending_recovery {
                    match kind {
                        RecoveryActionKind::RenewQuickLogin => {
                            self.open_add_modal(ctx, AccountModalTab::QuickLogin, Some(id));
                        }
                        RecoveryActionKind::EditCookie => {
                            self.open_add_modal(ctx, AccountModalTab::CookieInfo, Some(id));
                        }
                        RecoveryActionKind::EditPolicy => {
                            self.open_add_modal(ctx, AccountModalTab::Policy, Some(id));
                        }
                        RecoveryActionKind::OpenRobloxUpdate => {
                            let _ = Command::new("cmd")
                                .args(["/c", "start", "", "https://www.roblox.com/download"])
                                .spawn();
                        }
                        RecoveryActionKind::OpenRobloxWeb => {
                            let _ = Command::new("cmd")
                                .args(["/c", "start", "", "https://www.roblox.com/home"])
                                .spawn();
                        }
                        RecoveryActionKind::RunAsAdmin => {
                            match relaunch_as_admin() {
                                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                                Err(e) => self.push_toast(e, true),
                            }
                        }
                        RecoveryActionKind::OpenDiagnose => {
                            self.diag_modal_open = true;
                            self.trigger_diagnostics(ctx);
                        }
                        RecoveryActionKind::IncreaseStagger => {
                            let mut next = self.cfg.clone();
                            next.launch_stagger_sec = (next.launch_stagger_sec + 5).min(60);
                            self.persist_config(ctx, next);
                            self.push_toast("Increased launch stagger delay by +5s", false);
                        }
                        RecoveryActionKind::RetryLaunch => {
                            let ctrl = Arc::clone(&self.ctrl);
                            let tx = self.tx.clone();
                            let c = ctx.clone();
                            thread::spawn(move || {
                                match ctrl.reset_account_fatal_and_launch(&id) {
                                    Ok(snap) => {
                                        let _ = tx.send(BgEvent::Snapshot(snap));
                                        let _ = tx.send(BgEvent::Toast("Reset & relaunched account".to_string(), false));
                                    }
                                    Err(e) => {
                                        let _ = tx.send(BgEvent::Snapshot(ctrl.snapshot()));
                                        let _ = tx.send(BgEvent::Toast(e, true));
                                    }
                                }
                                c.request_repaint();
                            });
                        }
                    }
                }
            });

        // Modals
        self.render_account_modal(ctx, accent);
        self.render_wizard_modal(ctx, accent);
        self.render_workspace_modal(ctx, accent);
        self.render_diagnostics_modal(ctx, accent);
        self.render_safe_mode_modal(ctx, accent);
        self.render_backup_modal(ctx, accent);
        self.render_whats_new_modal(ctx, accent);
        self.render_confirm_dialogs(ctx);

        // Floating bottom-left toasts
        if !self.toasts.is_empty() {
            egui::Area::new(Id::new("toast_overlay"))
                .anchor(egui::Align2::LEFT_BOTTOM, Vec2::new(16.0, -44.0))
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(ctx, |ui| {
                    for t in &self.toasts {
                        let (bg, border) = if t.is_err {
                            (Color32::from_rgb(55, 18, 22), Color32::from_rgb(239, 68, 68))
                        } else {
                            (Color32::from_rgb(18, 32, 26), accent)
                        };
                        egui::Frame::none()
                            .fill(bg)
                            .stroke(Stroke::new(1.0_f32, border))
                            .rounding(Rounding::same(8.0))
                            .inner_margin(Margin::symmetric(12.0, 8.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new(&t.message).size(12.5).color(Color32::WHITE));
                            });
                        ui.add_space(4.0);
                    }
                });
        }
    }
}

impl RainbloxApp {
    #[allow(clippy::too_many_arguments)]
    fn render_account_card(
        &mut self,
        ui: &mut egui::Ui,
        acc: &AccountSnapshot,
        accent: Color32,
        pending_move: &mut Option<(String, bool)>,
        pending_launch: &mut Option<String>,
        pending_kill: &mut Option<String>,
        pending_focus: &mut Option<String>,
        pending_edit: &mut Option<(String, AccountModalTab)>,
        pending_delete: &mut Option<(String, String)>,
        pending_game_switch: &mut Option<(String, String)>,
        pending_recovery: &mut Option<(String, RecoveryActionKind)>,
    ) {
        let strings = tr(&self.cfg.language);
        let density = self.cfg.view_density.as_str();
        let pad = match density {
            "compact" => 8.0,
            "list" => 6.0,
            _ => 11.0,
        };

        let is_dragging_this = egui::DragAndDrop::payload::<String>(ui.ctx())
            .is_some_and(|p| p.as_str() == acc.account_id);
        let is_live = acc.enabled && matches!(acc.status.as_str(), "IN_GAME" | "JOINING" | "LAUNCHING" | "TELEPORTING");
        let card_border = if is_dragging_this {
            accent
        } else if is_live {
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 90)
        } else {
            Color32::from_rgb(40, 48, 66)
        };
        let frame = egui::Frame::none()
            .fill(if is_dragging_this {
                tint_dark(Color32::from_rgb(21, 25, 35), accent, 0.08)
            } else {
                Color32::from_rgb(21, 25, 35)
            })
            .stroke(Stroke::new(if is_dragging_this { 1.5_f32 } else { 1.0_f32 }, card_border))
            .rounding(Rounding::same(10.0))
            .inner_margin(Margin::same(pad));

        frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                let (st_bg, st_fg) = status_colors(&acc.status, accent);

                // Card Header Row
                ui.horizontal(|ui| {
                    let grip_tip = if is_en(&self.cfg.language) {
                        "Drag to move between Paused and Active lanes"
                    } else {
                        "ลากเพื่อย้ายระหว่างฝั่งปิดทำงานและทำงาน"
                    };
                    let grip_resp = drag_grip_handle(ui, Color32::from_rgb(92, 104, 126)).on_hover_text(grip_tip);
                    grip_resp.dnd_set_drag_payload(acc.account_id.clone());

                    let mut sel = self.selected_ids.contains(&acc.account_id);
                    if ui.checkbox(&mut sel, "").changed() {
                        if sel {
                            self.selected_ids.insert(acc.account_id.clone());
                        } else {
                            self.selected_ids.remove(&acc.account_id);
                        }
                    }

                    let title_scope = ui.scope(|ui| {
                        ui.horizontal(|ui| {
                            paint_avatar(ui, &acc.label, st_fg);

                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&acc.label)
                                        .strong()
                                        .size(if density == "list" { 13.5 } else { 15.0 })
                                        .color(Color32::WHITE),
                                );
                                if density != "list" {
                                    ui.label(
                                        RichText::new(format!("@{} | ID {}", acc.username, acc.user_id))
                                            .size(11.0)
                                            .color(Color32::from_rgb(148, 163, 184)),
                                    );
                                }
                            });
                        });
                    });
                    let title_drag = ui
                        .interact(
                            title_scope.response.rect,
                            Id::new(("card_title_drag", &acc.account_id)),
                            egui::Sense::drag(),
                        )
                        .on_hover_cursor(egui::CursorIcon::Grab)
                        .on_hover_text(grip_tip);
                    title_drag.dnd_set_drag_payload(acc.account_id.clone());

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(strings.btn_edit).on_hover_text(strings.btn_edit).clicked() {
                            *pending_edit = Some((acc.account_id.clone(), AccountModalTab::Policy));
                        }
                        status_pill(ui, status_label(&self.cfg.language, &acc.status), st_bg, st_fg, st_fg);

                        let (hp_bg, hp_fg) = if acc.health_score >= 80 {
                            (tint_dark(Color32::from_rgb(16, 20, 30), accent, 0.16), accent)
                        } else if acc.health_score >= 50 {
                            (Color32::from_rgb(56, 42, 16), Color32::from_rgb(251, 191, 36))
                        } else {
                            (Color32::from_rgb(65, 22, 24), Color32::from_rgb(248, 113, 113))
                        };
                        let hp_tip = if is_en(&self.cfg.language) {
                            format!(
                                "Health {}/100\nDisconnects: {}\nJoin Success: {}%\nRAM: {} MB",
                                acc.health_score, acc.disconnect_count, acc.join_success_rate_pct, acc.ram_mb
                            )
                        } else {
                            format!(
                                "สุขภาพ {}/100\nหลุดทั้งหมด: {} ครั้ง\nเข้าเกมสำเร็จ: {}%\nใช้ RAM: {} MB",
                                acc.health_score, acc.disconnect_count, acc.join_success_rate_pct, acc.ram_mb
                            )
                        };
                        egui::Frame::none()
                            .fill(hp_bg)
                            .rounding(Rounding::same(10.0))
                            .inner_margin(Margin::symmetric(7.0, 2.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new(format!("HP {}", acc.health_score)).size(10.5).strong().color(hp_fg))
                                    .on_hover_text(hp_tip);
                            });

                        if let Some(sec) = acc.next_rejoin_in_sec {
                            let cd_txt = if is_en(&self.cfg.language) {
                                format!("Rejoin {sec}s")
                            } else {
                                format!("รีจอยน์ใน {sec}s")
                            };
                            badge(ui, &cd_txt, Color32::from_rgb(56, 42, 16), Color32::from_rgb(251, 191, 36));
                        } else if let Some(rsec) = acc.next_restart_in_sec {
                            let mins = (rsec + 59) / 60;
                            let r_txt = if is_en(&self.cfg.language) {
                                format!("Restart {mins}m")
                            } else {
                                format!("รีสตาร์ท {mins}m")
                            };
                            badge(ui, &r_txt, Color32::from_rgb(28, 33, 45), Color32::from_rgb(180, 192, 210));
                        }
                    });
                });

                // Game selector & Policy Badges
                if density != "list" {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        let current_preset = if acc.game_preset_id.is_empty() {
                            "__custom__".to_string()
                        } else {
                            acc.game_preset_id.clone()
                        };
                        let selected_lbl = if current_preset == "__custom__" {
                            format!("{} ({})", acc.game_name, acc.place_id)
                        } else {
                            self.cfg
                                .game_presets
                                .iter()
                                .find(|p| p.preset_id == current_preset)
                                .map(|p| format!("{} ({})", p.name, p.place_id))
                                .unwrap_or_else(|| acc.game_name.clone())
                        };
                        let mut next_preset = current_preset.clone();
                        egui::ComboBox::from_id_salt(("card_game", &acc.account_id))
                            .selected_text(selected_lbl)
                            .width(205.0)
                            .show_ui(ui, |ui| {
                                for p in &self.cfg.game_presets {
                                    ui.selectable_value(&mut next_preset, p.preset_id.clone(), format!("{} ({})", p.name, p.place_id));
                                }
                                ui.selectable_value(&mut next_preset, "__custom__".to_string(), strings.custom_game);
                            });
                        if next_preset != current_preset {
                            *pending_game_switch = Some((acc.account_id.clone(), next_preset));
                        }

                        if !acc.group_tag.is_empty() {
                            badge(ui, &acc.group_tag, tint_dark(Color32::from_rgb(17, 21, 32), accent, 0.16), accent);
                        }
                        if acc.join_mode != "auto" {
                            badge(ui, &acc.join_mode.to_ascii_uppercase(), Color32::from_rgb(28, 33, 45), Color32::from_rgb(203, 213, 225));
                        }
                        if acc.periodic_restart_min > 0 {
                            let per_lbl = if crate::i18n::is_en(&self.cfg.language) {
                                format!("Every {}m", acc.periodic_restart_min)
                            } else {
                                format!("รีสตาร์ททุก {}m", acc.periodic_restart_min)
                            };
                            badge(ui, &per_lbl, Color32::from_rgb(28, 33, 45), Color32::from_rgb(203, 213, 225));
                        }
                        if let Some(slot) = acc.window_slot {
                            badge(
                                ui,
                                &format!("Zone #{slot}"),
                                tint_dark(Color32::from_rgb(17, 21, 32), accent, 0.22),
                                accent,
                            );
                        }
                        if let Some(ref rect) = acc.window_rect {
                            badge(
                                ui,
                                &format!("{}x{}", rect.width, rect.height),
                                Color32::from_rgb(28, 33, 45),
                                Color32::from_rgb(190, 204, 224),
                            );
                        }
                    });
                }

                // Fatal Error & Recommended Fix Box
                if let Some(advice) = advice_for_status(&acc.status, acc.fatal_paused, &acc.last_event) {
                    let en = is_en(&self.cfg.language);
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(Color32::from_rgb(46, 20, 24))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(153, 45, 45)))
                        .rounding(Rounding::same(7.0))
                        .inner_margin(Margin::symmetric(9.0, 6.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let title = if en { advice.title_en } else { advice.title_th };
                            let cause = if en { advice.cause_en } else { advice.cause_th };
                            ui.label(RichText::new(title).size(11.5).strong().color(Color32::from_rgb(254, 202, 202)));
                            ui.add(
                                egui::Label::new(
                                    RichText::new(cause).size(11.0).color(Color32::from_rgb(252, 165, 165)),
                                )
                                .wrap(),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                for act in &advice.actions {
                                    let lbl = if en { act.label_en } else { act.label_th };
                                    if ui
                                        .add(
                                            egui::Button::new(RichText::new(lbl).size(11.0).strong().color(Color32::BLACK))
                                                .fill(Color32::from_rgb(251, 191, 36))
                                                .rounding(Rounding::same(5.0)),
                                        )
                                        .clicked()
                                    {
                                        *pending_recovery = Some((acc.account_id.clone(), act.kind));
                                    }
                                }
                            });
                        });
                }

                // Inset Telemetry Strip
                ui.add_space(6.0);
                egui::Frame::none()
                    .fill(Color32::from_rgb(13, 16, 24))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(32, 39, 56)))
                    .rounding(Rounding::same(7.0))
                    .inner_margin(Margin::symmetric(8.0, 5.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let dot_c = if acc.enabled { accent } else { Color32::from_rgb(100, 116, 139) };
                            paint_dot(ui, dot_c, 3.5);
                            let watch_lbl = if crate::i18n::is_en(&self.cfg.language) {
                                if acc.enabled { "Watching" } else { "Paused" }
                            } else if acc.enabled {
                                "เฝ้าดูอยู่"
                            } else {
                                "พัก"
                            };
                            let watch_c = if acc.enabled { accent } else { Color32::from_rgb(110, 122, 142) };
                            let pid_txt = acc.pid.map(|p| format!("PID {p} | ")).unwrap_or_default();
                            let msg = format!("{pid_txt}{}", acc.last_event);
                            let msg_max_w = (ui.available_width() - 72.0).max(80.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(msg_max_w, 16.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&msg)
                                                .size(11.5)
                                                .color(Color32::from_rgb(190, 200, 216)),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&acc.last_event);
                                },
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(watch_lbl).size(11.0).strong().color(watch_c));
                            });
                        });
                    });

                // Card Actions Footer
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let metrics_txt = if crate::i18n::is_en(&self.cfg.language) {
                        format!(
                            "Rejoin {}x | Disc {}x | OK {}% | {} MB",
                            acc.rejoin_count, acc.disconnect_count, acc.join_success_rate_pct, acc.ram_mb
                        )
                    } else {
                        format!(
                            "รีจอยน์ {}x | หลุด {}x | สำเร็จ {}% | {} MB",
                            acc.rejoin_count, acc.disconnect_count, acc.join_success_rate_pct, acc.ram_mb
                        )
                    };
                    ui.label(RichText::new(metrics_txt).size(11.0).color(Color32::from_rgb(148, 163, 184)));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new(strings.btn_delete).size(11.5).color(Color32::from_rgb(148, 163, 184))).small()).clicked() {
                            *pending_delete = Some((acc.account_id.clone(), acc.label.clone()));
                        }

                        let has_pid = acc.pid.is_some();
                        if has_pid {
                            if icon_text_btn(
                                ui,
                                "stop",
                                strings.btn_stop,
                                Color32::from_rgb(78, 24, 28),
                                Color32::from_rgb(254, 202, 202),
                                Stroke::new(1.0_f32, Color32::from_rgb(153, 45, 45)),
                                true,
                            )
                            .clicked()
                            {
                                *pending_kill = Some(acc.account_id.clone());
                            }
                            if icon_text_btn(
                                ui,
                                "focus",
                                strings.btn_focus,
                                Color32::from_rgb(26, 33, 48),
                                Color32::from_rgb(219, 234, 254),
                                Stroke::new(1.0_f32, Color32::from_rgb(59, 82, 128)),
                                true,
                            )
                            .clicked()
                            {
                                *pending_focus = Some(acc.account_id.clone());
                            }
                        } else if acc.status == "AUTH_ERROR" {
                            if ui.small_button(strings.refresh_ql).clicked() {
                                *pending_edit = Some((acc.account_id.clone(), AccountModalTab::QuickLogin));
                            }
                        } else if icon_text_btn(
                            ui,
                            "play",
                            strings.btn_launch,
                            Color32::from_rgb(248, 250, 252),
                            Color32::from_rgb(9, 11, 15),
                            Stroke::new(1.0_f32, Color32::from_rgb(226, 232, 240)),
                            true,
                        )
                        .clicked()
                        {
                            *pending_launch = Some(acc.account_id.clone());
                        }

                        if acc.enabled {
                            if ui.small_button(strings.move_inactive).clicked() {
                                *pending_move = Some((acc.account_id.clone(), false));
                            }
                        } else if ui.small_button(strings.move_active).clicked() {
                            *pending_move = Some((acc.account_id.clone(), true));
                        }
                    });
                });
        });

        if is_dragging_this {
            if let Some(pos) = ui.ctx().pointer_interact_pos() {
                let (_, st_fg) = status_colors(&acc.status, accent);
                egui::Area::new(Id::new(("drag_ghost", &acc.account_id)))
                    .fixed_pos(pos + Vec2::new(12.0, 12.0))
                    .order(egui::Order::Tooltip)
                    .interactable(false)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::none()
                            .fill(Color32::from_rgb(24, 30, 44))
                            .stroke(Stroke::new(1.5_f32, accent))
                            .rounding(Rounding::same(8.0))
                            .inner_margin(Margin::symmetric(10.0, 6.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    paint_dot(ui, st_fg, 3.5);
                                    ui.label(RichText::new(&acc.label).strong().size(12.5).color(Color32::WHITE));
                                });
                            });
                    });
            }
        }
    }

    fn render_settings_drawer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, accent: Color32) {
        let strings = tr(&self.cfg.language);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.drawer_tab, SettingsTab::GamesAndRejoin, strings.settings_tab);
            ui.selectable_value(&mut self.drawer_tab, SettingsTab::Appearance, strings.appearance_tab);
            ui.selectable_value(&mut self.drawer_tab, SettingsTab::Alerts, strings.alerts_tab);
            ui.selectable_value(&mut self.drawer_tab, SettingsTab::Logs, "Logs");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button(strings.close).clicked() {
                    self.drawer_open = false;
                }
            });
        });
        ui.separator();

        egui::ScrollArea::vertical().id_salt("drawer_scroll").show(ui, |ui| {
            match self.drawer_tab {
                SettingsTab::GamesAndRejoin => {
                    ui.label(RichText::new("Game Presets Library").strong());
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.new_preset_input).hint_text("Place ID or Roblox URL").desired_width(180.0));
                        if ui.button(strings.lookup).clicked() && !self.new_preset_input.trim().is_empty() {
                            if let Ok((pid, _)) = parse_target_override(&self.new_preset_input, &self.cfg.place_id) {
                                let auth = self.auth.clone();
                                let tx = self.tx.clone();
                                let c = ctx.clone();
                                thread::spawn(move || {
                                    let res = auth.fetch_game_info(&pid);
                                    let _ = tx.send(BgEvent::GameLookupResult(false, res));
                                    c.request_repaint();
                                });
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.new_preset_ps).hint_text("VIP link / code (optional)").desired_width(180.0));
                        if ui.button(strings.add_to_library).clicked() && !self.new_preset_input.trim().is_empty() {
                            if let Ok((pid, ps_parsed)) = parse_target_override(&self.new_preset_input, &self.cfg.place_id) {
                                let ps = if !self.new_preset_ps.trim().is_empty() {
                                    self.new_preset_ps.trim().to_string()
                                } else {
                                    ps_parsed
                                };
                                let info = self.new_preset_info.take().filter(|g| g.place_id == pid);
                                let preset = GamePreset {
                                    preset_id: format!("preset_{pid}_{}", chrono::Local::now().timestamp() % 10000),
                                    name: info.as_ref().map(|g| g.name.clone()).unwrap_or_else(|| format!("Place {pid}")),
                                    place_id: pid,
                                    universe_id: info.map(|g| g.universe_id).unwrap_or_default(),
                                    icon_url: String::new(),
                                    private_server_url: ps,
                                };
                                self.cfg_draft.game_presets.push(preset);
                                self.persist_config(ctx, self.cfg_draft.clone());
                                self.new_preset_input.clear();
                                self.new_preset_ps.clear();
                                self.push_toast("Added preset to library", false);
                            }
                        }
                    });

                    ui.add_space(6.0);
                    let mut remove_preset_id: Option<String> = None;
                    for p in &self.cfg_draft.game_presets {
                        ui.horizontal(|ui| {
                            ui.label(format!("{} ({})", p.name, p.place_id));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if self.cfg_draft.game_presets.len() > 1 && ui.small_button(strings.btn_delete).clicked() {
                                    remove_preset_id = Some(p.preset_id.clone());
                                }
                            });
                        });
                    }
                    if let Some(pid) = remove_preset_id {
                        self.cfg_draft.game_presets.retain(|p| p.preset_id != pid);
                        self.persist_config(ctx, self.cfg_draft.clone());
                    }

                    ui.separator();
                    ui.label("Default Place ID");
                    ui.text_edit_singleline(&mut self.cfg_draft.place_id);
                    ui.label("Default Private Server URL / Code");
                    ui.text_edit_singleline(&mut self.cfg_draft.private_server_url);

                    let en = crate::i18n::is_en(&self.cfg.language);
                    let lang_code = self.cfg.language.clone();
                    let timing_row = |ui: &mut egui::Ui, label_th: &str, label_en: &str, help_key: &str, val: &mut String| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(if en { label_en } else { label_th }).size(12.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add(egui::TextEdit::singleline(val).desired_width(68.0));
                            });
                        });
                        let tip = timing_help(&lang_code, help_key);
                        if !tip.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(tip).size(10.5).color(Color32::from_rgb(138, 150, 170)),
                                )
                                .wrap(),
                            );
                        }
                        ui.add_space(3.0);
                    };

                    timing_row(ui, "รอหลังหลุด (s)", "Disconnect Grace (s)", "disconnect_grace", &mut self.cfg_disc_grace);
                    timing_row(ui, "รอย้ายแมพ (s)", "Teleport Grace (s)", "teleport_grace", &mut self.cfg_tp_grace);
                    timing_row(ui, "รอเข้าเซิร์ฟเวอร์ (s)", "Join Timeout (s)", "join_timeout", &mut self.cfg_join_timeout);
                    timing_row(ui, "รอโหลดแมพ (s, 0=ปิด)", "Loading Map Timeout (s, 0=off)", "load_timeout", &mut self.cfg_load_timeout);
                    timing_row(ui, "รอโหลดช้า _MAP_CONFIG (s, 0=ปิด)", "Loading Slow Grace (s, 0=off)", "load_stall_grace", &mut self.cfg_load_stall_grace);
                    timing_row(ui, "รอค้างใน Tray (s)", "Tray Only Grace (s)", "tray_grace", &mut self.cfg_tray_grace);
                    timing_row(ui, "คูลดาวน์รีจอยน์ (s)", "Relaunch Cooldown (s)", "relaunch_cooldown", &mut self.cfg_cooldown);
                    timing_row(ui, "เว้นช่วงเปิดหลายจอ (s)", "Stagger Delay (s)", "launch_stagger", &mut self.cfg_stagger);
                    timing_row(ui, "รอจอค้าง Not Responding (s, 0=ปิด)", "Freeze Grace (s, 0=off)", "freeze_grace", &mut self.cfg_freeze_grace);

                    if ui.small_button(if en { "Reset Timing Defaults" } else { "คืนค่าเวลาแนะนำ (ค่าเริ่มต้น)" }).clicked() {
                        let def = AppConfig::default();
                        self.cfg_draft.disconnect_grace_sec = def.disconnect_grace_sec;
                        self.cfg_draft.teleport_grace_sec = def.teleport_grace_sec;
                        self.cfg_draft.join_timeout_sec = def.join_timeout_sec;
                        self.cfg_draft.load_timeout_sec = def.load_timeout_sec;
                        self.cfg_draft.load_stall_grace_sec = def.load_stall_grace_sec;
                        self.cfg_draft.tray_grace_sec = def.tray_grace_sec;
                        self.cfg_draft.relaunch_cooldown_sec = def.relaunch_cooldown_sec;
                        self.cfg_draft.launch_stagger_sec = def.launch_stagger_sec;
                        self.cfg_draft.freeze_grace_sec = def.freeze_grace_sec;
                        self.sync_draft_numbers();
                        self.push_toast("Reset timing fields to recommended defaults (click Save to apply)", false);
                    }

                    ui.separator();
                    ui.label(RichText::new(if en {
                        "Safe Mode & Concurrency Guard"
                    } else {
                        "Safe Mode: ป้องกันเปิดหลายจอเกินกำลังเครื่อง"
                    }).strong());
                    ui.checkbox(
                        &mut self.cfg_draft.safe_mode_enabled,
                        if en {
                            "Enable Safe Mode (warn on low RAM & cap concurrent sessions)"
                        } else {
                            "เปิดใช้ Safe Mode (เตือนทรัพยากรไม่พอและจำกัดจำนวนเปิดพร้อมกัน)"
                        },
                    );
                    ui.horizontal(|ui| {
                        ui.label(if en { "Max Concurrent:" } else { "จำกัดเปิดพร้อมกันสูงสุด:" });
                        ui.add(egui::DragValue::new(&mut self.cfg_draft.safe_mode_max_concurrent).range(1..=32).suffix(" จอ"));
                    });
                    ui.horizontal(|ui| {
                        ui.label(if en { "Min Free RAM:" } else { "RAM สำรองขั้นต่ำ:" });
                        ui.add(egui::DragValue::new(&mut self.cfg_draft.safe_mode_min_free_ram_mb).range(256..=32768).suffix(" MB"));
                        ui.label(if en { "Est/Acc:" } else { "RAM/จอ:" });
                        ui.add(egui::DragValue::new(&mut self.cfg_draft.safe_mode_est_ram_per_account_mb).range(150..=4096).suffix(" MB"));
                    });

                    ui.separator();
                    ui.checkbox(&mut self.cfg_draft.require_internet, "Require Internet Check");
                    ui.checkbox(&mut self.cfg_draft.auto_start_watchdog, "Auto-Start Watchdog on Open");
                    ui.checkbox(&mut self.cfg_draft.enable_multi_instance, "Enable Multi-Instance Lock");
                    ui.checkbox(&mut self.cfg_draft.auto_tile_windows, "Auto-Tile Windows In-Game");

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(primary_btn(strings.save)).clicked() {
                            if let Ok(v) = self.cfg_disc_grace.trim().parse::<u64>() {
                                self.cfg_draft.disconnect_grace_sec = v.max(1);
                            }
                            if let Ok(v) = self.cfg_tp_grace.trim().parse::<u64>() {
                                self.cfg_draft.teleport_grace_sec = v.max(1);
                            }
                            if let Ok(v) = self.cfg_join_timeout.trim().parse::<u64>() {
                                self.cfg_draft.join_timeout_sec = v.clamp(15, 1800);
                            }
                            if let Ok(v) = self.cfg_load_timeout.trim().parse::<u64>() {
                                self.cfg_draft.load_timeout_sec = if v == 0 { 0 } else { v.clamp(15, 1800) };
                            }
                            if let Ok(v) = self.cfg_load_stall_grace.trim().parse::<u64>() {
                                self.cfg_draft.load_stall_grace_sec = if v == 0 { 0 } else { v.clamp(5, 1800) };
                            }
                            if let Ok(v) = self.cfg_tray_grace.trim().parse::<u64>() {
                                self.cfg_draft.tray_grace_sec = v.clamp(1, 300);
                            }
                            if let Ok(v) = self.cfg_cooldown.trim().parse::<u64>() {
                                self.cfg_draft.relaunch_cooldown_sec = v.max(1);
                            }
                            if let Ok(v) = self.cfg_stagger.trim().parse::<u64>() {
                                self.cfg_draft.launch_stagger_sec = v;
                            }
                            if let Ok(v) = self.cfg_freeze_grace.trim().parse::<u64>() {
                                self.cfg_draft.freeze_grace_sec = v.min(600);
                            }
                            self.persist_config(ctx, self.cfg_draft.clone());
                            self.push_toast("Saved Watchdog settings", false);
                        }
                        if ui.button(strings.rejoin_all).clicked() {
                            let enabled_cnt = self.snapshot.accounts.iter().filter(|a| a.enabled).count();
                            self.trigger_safe_mode_or_run(ctx, enabled_cnt, SafeModePendingAction::RejoinAll);
                        }
                        if ui.button(strings.run_admin).clicked() {
                            match relaunch_as_admin() {
                                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                                Err(e) => self.push_toast(e, true),
                            }
                        }
                    });
                }
                SettingsTab::Appearance => {
                    ui.label("Language");
                    ui.horizontal(|ui| {
                        for (code, name) in [("th", "ไทย (Thai)"), ("en", "English")] {
                            if ui.selectable_label(self.cfg_draft.language == code, name).clicked() {
                                self.cfg_draft.language = code.to_string();
                                self.persist_config(ctx, self.cfg_draft.clone());
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.label("View Density");
                    ui.horizontal(|ui| {
                        for d in ["card", "compact", "list"] {
                            if ui.selectable_label(self.cfg_draft.view_density == d, d).clicked() {
                                self.cfg_draft.view_density = d.to_string();
                                self.persist_config(ctx, self.cfg_draft.clone());
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.label("Accent Theme");
                    ui.horizontal_wrapped(|ui| {
                        for th in ["emerald", "violet", "sky", "amber", "mono"] {
                            let c = accent_color(th);
                            let selected = self.cfg_draft.accent_theme == th;
                            let stroke = if selected {
                                Stroke::new(1.5_f32, c)
                            } else {
                                Stroke::new(1.0_f32, Color32::from_rgb(46, 54, 70))
                            };
                            if pill_status_btn(
                                ui,
                                c,
                                th,
                                if selected { Color32::from_rgb(30, 36, 48) } else { Color32::from_rgb(20, 24, 34) },
                                Color32::WHITE,
                                stroke,
                            )
                            .clicked()
                            {
                                self.cfg_draft.accent_theme = th.to_string();
                                self.persist_config(ctx, self.cfg_draft.clone());
                            }
                        }
                    });

                    ui.separator();
                    let snap_title = if crate::i18n::is_en(&self.cfg.language) {
                        "Roblox Window Snap Layouts"
                    } else {
                        "รูปแบบจัดเรียงหน้าต่าง (Snap Layouts)"
                    };
                    ui.label(RichText::new(snap_title).strong());
                    let mon_lbl = self
                        .monitors
                        .get(self.cfg_draft.window_monitor)
                        .map(|m| m.label.clone())
                        .unwrap_or_else(|| "Primary".to_string());
                    ui.horizontal(|ui| {
                        ui.label("Monitor:");
                        egui::ComboBox::from_id_salt("cfg_monitor_combo")
                            .selected_text(mon_lbl)
                            .show_ui(ui, |ui| {
                                for m in &self.monitors {
                                    ui.selectable_value(&mut self.cfg_draft.window_monitor, m.index, &m.label);
                                }
                            });
                        ui.label("Gap:");
                        ui.add(egui::DragValue::new(&mut self.cfg_draft.window_gap_px).range(0..=48).suffix(" px"));
                    });

                    // Visual Windows 11-style Snap Layout Tray
                    egui::Frame::none()
                        .fill(Color32::from_rgb(24, 27, 34))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(46, 54, 70)))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(Margin::symmetric(8.0, 8.0))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(5.0, 6.0);
                                let layouts = [
                                    ("split_50_50", "50 / 50"),
                                    ("split_65_35", "65 / 35"),
                                    ("left_main_2_right", "1 + 2"),
                                    ("grid_2x2", "2 x 2"),
                                    ("cols_3", "3 Cols"),
                                    ("grid", "Auto"),
                                ];
                                for (mode_id, mode_lbl) in layouts {
                                    let selected = self.cfg_draft.window_layout_mode == mode_id;
                                    if paint_snap_card(ui, mode_id, mode_lbl, selected, accent).clicked() {
                                        self.cfg_draft.window_layout_mode = mode_id.to_string();
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.selectable_value(
                                    &mut self.cfg_draft.window_layout_mode,
                                    "custom_size".to_string(),
                                    "Custom Fixed Size (W x H)",
                                );
                            });
                        });

                    if self.cfg_draft.window_layout_mode == "custom_size" {
                        ui.horizontal(|ui| {
                            ui.label("W:");
                            ui.add(egui::DragValue::new(&mut self.cfg_draft.window_width).range(320..=3840));
                            ui.label("H:");
                            ui.add(egui::DragValue::new(&mut self.cfg_draft.window_height).range(240..=2160));
                        });
                    }
                    let (mon_w, mon_h) = self
                        .monitors
                        .get(self.cfg_draft.window_monitor)
                        .map(|m| (m.width, m.height))
                        .unwrap_or((1920, 1080));
                    paint_snap_monitor_preview(
                        ui,
                        &self.cfg_draft.window_layout_mode,
                        self.cfg_draft.window_gap_px,
                        mon_w,
                        mon_h,
                        &self.snapshot.accounts,
                        &self.window_rect_drafts,
                        accent,
                    );

                    self.render_account_window_layout_editor(ui, ctx, accent);

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(strings.tile_now).clicked() {
                            self.persist_config(ctx, self.cfg_draft.clone());
                            let ctrl = Arc::clone(&self.ctrl);
                            let tx = self.tx.clone();
                            let c = ctx.clone();
                            thread::spawn(move || {
                                let n = ctrl.tile_windows_now();
                                let _ = tx.send(BgEvent::Toast(format!("Tiled {n} windows"), false));
                                c.request_repaint();
                            });
                        }
                        if ui.add(primary_btn(strings.save)).clicked() {
                            self.persist_config(ctx, self.cfg_draft.clone());
                            self.push_toast("Saved appearance & layout", false);
                        }
                    });

                    ui.separator();
                    let en = crate::i18n::is_en(&self.cfg.language);
                    egui::Frame::none()
                        .fill(Color32::from_rgb(20, 24, 34))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(46, 54, 70)))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let p_hdr = if en {
                                    "Potato Mode & Resource Saver"
                                } else {
                                    "โหมด Potato & ประหยัดทรัพยากร (CPU / GPU / RAM)"
                                };
                                ui.label(RichText::new(p_hdr).strong().color(Color32::WHITE));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let active_any = self.potato_tex_active
                                        || self.cfg_draft.low_graphics_mode
                                        || self.cfg_draft.eco_cpu_mode != "off";
                                    if active_any {
                                        badge(
                                            ui,
                                            if en { "Potato Active" } else { "Potato ทำงานอยู่" },
                                            tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.20),
                                            accent,
                                        );
                                    }
                                });
                            });

                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                let full_btn_lbl = if en {
                                    "Enable Full Potato Mode (320x240 + 15FPS + Textures + Eco)"
                                } else {
                                    "เปิดโหมด Potato เต็มรูปแบบ (320x240 + 15FPS + ล้างภาพ + Eco)"
                                };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(full_btn_lbl).strong().color(Color32::BLACK),
                                        )
                                        .fill(accent)
                                        .rounding(Rounding::same(7.0)),
                                    )
                                    .clicked()
                                {
                                    self.cfg_draft.window_layout_mode = "custom_size".to_string();
                                    self.cfg_draft.window_width = 320;
                                    self.cfg_draft.window_height = 240;
                                    self.cfg_draft.fps_cap = 15;
                                    self.cfg_draft.low_graphics_mode = true;
                                    self.cfg_draft.potato_textures = true;
                                    self.cfg_draft.potato_xml_settings = true;
                                    self.cfg_draft.eco_cpu_mode = "eco".to_string();
                                    self.cfg_draft.ram_trim_enabled = true;
                                    self.persist_config(ctx, self.cfg_draft.clone());

                                    let ctrl = Arc::clone(&self.ctrl);
                                    let tx = self.tx.clone();
                                    let c = ctx.clone();
                                    thread::spawn(move || {
                                        let ff_ok = apply_roblox_client_settings(15, true, None).is_ok();
                                        let xml_ok =
                                            apply_roblox_global_basic_settings(true, true, None).is_ok();
                                        let tex_moved = apply_potato_textures(None)
                                            .map(|r| r.moved_entries)
                                            .unwrap_or(0);
                                        let eco_n = ctrl.apply_eco_cpu_now("eco");
                                        let trim_rep = ctrl.trim_roblox_memory_now();
                                        let tiled = ctrl.tile_windows_now();
                                        let tex_active = is_potato_textures_active(None);
                                        let msg = format!(
                                            "Full Potato applied (FFlags:{}, XML:{}, Tex:{}, Eco:{}, Freed:{}MB, Tiled:{})",
                                            if ff_ok { "OK" } else { "Skip" },
                                            if xml_ok { "OK" } else { "Skip" },
                                            tex_moved,
                                            eco_n,
                                            trim_rep.freed_mb,
                                            tiled
                                        );
                                        let _ = tx.send(BgEvent::PotatoStateRefreshed {
                                            tex_active,
                                            toast: Some((msg, false)),
                                        });
                                        c.request_repaint();
                                    });
                                }

                                let restore_all_lbl = if en { "Restore Normal" } else { "คืนค่าปกติทั้งหมด" };
                                if ui.button(restore_all_lbl).clicked() {
                                    self.cfg_draft.fps_cap = 60;
                                    self.cfg_draft.low_graphics_mode = false;
                                    self.cfg_draft.potato_textures = false;
                                    self.cfg_draft.potato_xml_settings = false;
                                    self.cfg_draft.eco_cpu_mode = "off".to_string();
                                    self.cfg_draft.ram_trim_enabled = false;
                                    self.persist_config(ctx, self.cfg_draft.clone());

                                    let ctrl = Arc::clone(&self.ctrl);
                                    let tx = self.tx.clone();
                                    let c = ctx.clone();
                                    thread::spawn(move || {
                                        let _ = apply_roblox_client_settings(60, false, None);
                                        let _ = restore_roblox_global_basic_settings(None);
                                        let tex_restored = restore_potato_textures(None).unwrap_or(0);
                                        let _ = ctrl.apply_eco_cpu_now("off");
                                        let tex_active = is_potato_textures_active(None);
                                        let _ = tx.send(BgEvent::PotatoStateRefreshed {
                                            tex_active,
                                            toast: Some((
                                                format!("Restored normal settings (Textures restored: {tex_restored})"),
                                                false,
                                            )),
                                        });
                                        c.request_repaint();
                                    });
                                }
                            });

                            ui.add_space(6.0);
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                ui.label("FPS Cap:");
                                for (val, lbl) in [
                                    (10u32, "10"),
                                    (15, "15"),
                                    (20, "20"),
                                    (30, "30"),
                                    (60, "60"),
                                    (120, "120"),
                                    (0, "Unlimited"),
                                ] {
                                    if ui.selectable_label(self.cfg_draft.fps_cap == val, lbl).clicked() {
                                        self.cfg_draft.fps_cap = val;
                                    }
                                }
                            });
                            ui.checkbox(
                                &mut self.cfg_draft.low_graphics_mode,
                                if en {
                                    "Potato FFlags (Voxel lighting, no shadows, no grass/PostFx)"
                                } else {
                                    "Potato FFlags (แสง Voxel, ปิดเงา, ปิดหญ้า & PostFx)"
                                },
                            );
                            ui.checkbox(
                                &mut self.cfg_draft.potato_xml_settings,
                                if en {
                                    "GlobalBasicSettings XML: Quality Level 1 + Mute Volume (0)"
                                } else {
                                    "GlobalBasicSettings XML: ภาพระดับ 1 + ปิดเสียงเกม (0)"
                                },
                            );
                            ui.horizontal_wrapped(|ui| {
                                let apply_lbl = if en {
                                    "Save & Apply FFlags + XML"
                                } else {
                                    "บันทึกและเขียนค่าใส่ Roblox"
                                };
                                if ui.button(apply_lbl).clicked() {
                                    let fps = self.cfg_draft.fps_cap;
                                    let low = self.cfg_draft.low_graphics_mode;
                                    let apply_xml = self.cfg_draft.potato_xml_settings;
                                    self.persist_config(ctx, self.cfg_draft.clone());
                                    let tx = self.tx.clone();
                                    let c = ctx.clone();
                                    thread::spawn(move || {
                                        let ff_res = apply_roblox_client_settings(fps, low, None);
                                        let xml_note = if apply_xml {
                                            match apply_roblox_global_basic_settings(true, true, None) {
                                                Ok(_) => " + XML OK",
                                                Err(_) => " + XML skipped",
                                            }
                                        } else {
                                            ""
                                        };
                                        match ff_res {
                                            Ok(path) => {
                                                let _ = tx.send(BgEvent::Toast(
                                                    format!("Updated {}{}", path.display(), xml_note),
                                                    false,
                                                ));
                                            }
                                            Err(e) => {
                                                let _ = tx.send(BgEvent::Toast(e, true));
                                            }
                                        }
                                        c.request_repaint();
                                    });
                                }
                                let nv_lbl = if en {
                                    "NVIDIA Control Panel"
                                } else {
                                    "ตั้งล็อก FPS ใน NVIDIA"
                                };
                                let nv_tip = if en {
                                    "Open NVIDIA Control Panel -> Manage 3D Settings -> RobloxPlayerBeta.exe -> Background Application Max Frame Rate = 20 FPS"
                                } else {
                                    "เปิด NVIDIA Control Panel -> Manage 3D Settings -> Program Settings (RobloxPlayerBeta.exe) -> ตั้ง Background Application Max Frame Rate = 20 FPS เพื่อบังคับระดับไดรเวอร์ 100%"
                                };
                                if ui.button(nv_lbl).on_hover_text(nv_tip).clicked() {
                                    if let Err(e) = open_nvidia_control_panel() {
                                        self.push_toast(e, true);
                                    }
                                }
                            });

                            ui.add_space(4.0);
                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Potato Textures (PlatformContent\\pc\\textures)").size(12.0).strong());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if self.potato_tex_active {
                                        badge(
                                            ui,
                                            if en { "Moved" } else { "ย้ายแล้ว" },
                                            tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.18),
                                            accent,
                                        );
                                    } else {
                                        badge(
                                            ui,
                                            if en { "Original" } else { "เดิม" },
                                            Color32::from_rgb(30, 35, 46),
                                            Color32::LIGHT_GRAY,
                                        );
                                    }
                                });
                            });
                            ui.checkbox(
                                &mut self.cfg_draft.potato_textures,
                                if en {
                                    "Auto re-apply Potato Textures after Roblox updates"
                                } else {
                                    "เปิด Potato Textures อัตโนมัติเมื่อ Roblox อัปเดตเวอร์ชันใหม่"
                                },
                            );
                            ui.horizontal(|ui| {
                                if ui
                                    .button(if en { "Apply Potato Textures" } else { "ใช้ Potato Textures" })
                                    .clicked()
                                {
                                    self.cfg_draft.potato_textures = true;
                                    self.persist_config(ctx, self.cfg_draft.clone());
                                    let tx = self.tx.clone();
                                    let c = ctx.clone();
                                    thread::spawn(move || {
                                        let toast = match apply_potato_textures(None) {
                                            Ok(rep) => (
                                                format!(
                                                    "Potato Textures: moved {} entries (skipped locked: {})",
                                                    rep.moved_entries, rep.skipped_locked
                                                ),
                                                false,
                                            ),
                                            Err(e) => (e, true),
                                        };
                                        let _ = tx.send(BgEvent::PotatoStateRefreshed {
                                            tex_active: is_potato_textures_active(None),
                                            toast: Some(toast),
                                        });
                                        c.request_repaint();
                                    });
                                }
                                if ui
                                    .button(if en { "Restore Textures" } else { "คืนค่า Textures เดิม" })
                                    .clicked()
                                {
                                    self.cfg_draft.potato_textures = false;
                                    self.persist_config(ctx, self.cfg_draft.clone());
                                    let tx = self.tx.clone();
                                    let c = ctx.clone();
                                    thread::spawn(move || {
                                        let toast = match restore_potato_textures(None) {
                                            Ok(n) => (format!("Restored {n} texture entries"), false),
                                            Err(e) => (e, true),
                                        };
                                        let _ = tx.send(BgEvent::PotatoStateRefreshed {
                                            tex_active: is_potato_textures_active(None),
                                            toast: Some(toast),
                                        });
                                        c.request_repaint();
                                    });
                                }
                            });

                            ui.add_space(4.0);
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                ui.label(if en { "CPU Mode:" } else { "โหมดประหยัด CPU:" });
                                for (mode_id, lbl) in [
                                    ("off", "Normal"),
                                    ("below_normal", "Below Normal"),
                                    ("eco", "Eco Mode (Win11)"),
                                ] {
                                    if ui
                                        .selectable_label(self.cfg_draft.eco_cpu_mode == mode_id, lbl)
                                        .clicked()
                                    {
                                        self.cfg_draft.eco_cpu_mode = mode_id.to_string();
                                        self.persist_config(ctx, self.cfg_draft.clone());
                                    }
                                }
                                if ui
                                    .small_button(if en { "Apply to Open PIDs" } else { "ใช้กับจอที่เปิดอยู่" })
                                    .clicked()
                                {
                                    let mode = self.cfg_draft.eco_cpu_mode.clone();
                                    let n = self.ctrl.apply_eco_cpu_now(&mode);
                                    self.push_toast(
                                        format!("Applied CPU mode '{mode}' to {n} Roblox process(es)"),
                                        false,
                                    );
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(
                                    &mut self.cfg_draft.ram_trim_enabled,
                                    if en { "Auto Trim RAM every" } else { "คืน RAM อัตโนมัติทุก" },
                                );
                                let mut iv = self.cfg_draft.ram_trim_interval_sec as i32;
                                if ui
                                    .add(egui::DragValue::new(&mut iv).range(15..=600).suffix(" s"))
                                    .changed()
                                {
                                    self.cfg_draft.ram_trim_interval_sec = iv.clamp(15, 600) as u64;
                                }
                                if ui
                                    .small_button(if en { "Trim RAM Now" } else { "ล้าง RAM Roblox ทันที" })
                                    .clicked()
                                {
                                    let ctrl = Arc::clone(&self.ctrl);
                                    let tx = self.tx.clone();
                                    let c = ctx.clone();
                                    thread::spawn(move || {
                                        let rep = ctrl.trim_roblox_memory_now();
                                        let msg = format!(
                                            "Trimmed {} process(es): freed {} MB ({} MB -> {} MB)",
                                            rep.trimmed_count, rep.freed_mb, rep.before_mb, rep.after_mb
                                        );
                                        let _ = tx.send(BgEvent::Toast(msg, false));
                                        c.request_repaint();
                                    });
                                }
                            });
                        });

                    ui.separator();
                    ui.label(RichText::new("Setup & Backup (Excludes Cookies)").strong());
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(strings.run_wizard).clicked() {
                            self.drawer_open = false;
                            self.wizard = WizardState::from_config(&self.cfg);
                            self.wizard.open = true;
                        }
                        if ui.button(if en { "Encrypted Backup / Restore" } else { "Backup / Restore เข้ารหัส" }).clicked() {
                            self.backup_modal_open = true;
                        }
                        if ui.button(strings.export_cfg).clicked() {
                            if let Ok(json_str) = export_config_json(&self.cfg) {
                                if let Some(path) = rfd::FileDialog::new()
                                    .set_file_name("rainblox-config.json")
                                    .save_file()
                                {
                                    match fs::write(&path, json_str) {
                                        Ok(()) => self.push_toast("Exported config JSON", false),
                                        Err(e) => self.push_toast(e.to_string(), true),
                                    }
                                }
                            }
                        }
                        if ui.button(strings.import_cfg).clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("JSON", &["json"])
                                .pick_file()
                            {
                                match fs::read_to_string(&path) {
                                    Ok(raw) => {
                                        let mut report = validate_raw_import_file(&raw);
                                        let fname = path
                                            .file_name()
                                            .map(|n| n.to_string_lossy().to_string())
                                            .unwrap_or_else(|| "config.json".to_string());
                                        if report.is_allowed() {
                                            match import_config_json(&raw) {
                                                Ok(imported) => {
                                                    report.merge(validate_config_safety(&imported));
                                                    self.pending_import_review = Some(PendingImportReview {
                                                        filename: fname,
                                                        payload: ImportPayload::ConfigOnly(imported),
                                                        report,
                                                    });
                                                    self.backup_modal_open = true;
                                                }
                                                Err(e) => self.push_toast(e, true),
                                            }
                                        } else {
                                            self.pending_import_review = Some(PendingImportReview {
                                                filename: fname,
                                                payload: ImportPayload::ConfigOnly(self.cfg.clone()),
                                                report,
                                            });
                                            self.backup_modal_open = true;
                                        }
                                    }
                                    Err(e) => self.push_toast(e.to_string(), true),
                                }
                            }
                        }
                    });
                }
                SettingsTab::Alerts => {
                    let en = is_en(&self.cfg.language);
                    ui.label("Discord Webhook URL");
                    ui.text_edit_singleline(&mut self.cfg_draft.discord_webhook_url);
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(if en {
                            "Granular Event Triggers"
                        } else {
                            "เลือกเหตุการณ์ที่จะส่งแจ้งเตือนเข้า Discord"
                        })
                        .strong(),
                    );
                    ui.checkbox(
                        &mut self.cfg_draft.discord_alerts.notify_on_join_success,
                        if en {
                            "Joined Game Successfully (IN_GAME)"
                        } else {
                            "แจ้งเมื่อเข้าเกมสำเร็จ (IN_GAME)"
                        },
                    );
                    ui.checkbox(
                        &mut self.cfg_draft.discord_alerts.notify_on_rejoin,
                        if en {
                            "Every Rejoin / Relaunch"
                        } else {
                            "แจ้งทุกครั้งที่มีการรีจอยน์ (Rejoin)"
                        },
                    );
                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut self.cfg_draft.discord_alerts.notify_on_rejoin_threshold,
                            if en { "Alert when rejoins exceed" } else { "แจ้งเตือนเมื่อรีจอยน์เกิน" },
                        );
                        ui.add(
                            egui::DragValue::new(&mut self.cfg_draft.discord_alerts.rejoin_threshold_count)
                                .range(1..=100)
                                .suffix(if en { " times" } else { " ครั้ง" }),
                        );
                    });
                    ui.checkbox(
                        &mut self.cfg_draft.discord_alerts.notify_on_fatal_error,
                        if en {
                            "Fatal Error / Auto-Paused (Auth, 280, Ban, Max Retries)"
                        } else {
                            "แจ้งเมื่อหยุดเพราะ Error ร้ายแรง (Cookie หมดอายุ, 280, แบน, ครบโควตา)"
                        },
                    );
                    ui.checkbox(
                        &mut self.cfg_draft.discord_alerts.notify_on_safe_mode_limit,
                        if en {
                            "Safe Mode Concurrency Cap Reached"
                        } else {
                            "แจ้งเมื่อ Safe Mode ชะลอคิวเปิดจอเกินลิมิต"
                        },
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(strings.test_webhook).clicked() {
                            let url = self.cfg_draft.discord_webhook_url.clone();
                            let tx = self.tx.clone();
                            let c = ctx.clone();
                            thread::spawn(move || {
                                match crate::roblox_api::send_discord_webhook(
                                    &url,
                                    "Rainblox Webhook Test",
                                    "Connection successful from Rainblox Rust!",
                                    accent.r() as u32 * 65536 + accent.g() as u32 * 256 + accent.b() as u32,
                                ) {
                                    Ok(()) => {
                                        let _ = tx.send(BgEvent::Toast("Webhook test sent".to_string(), false));
                                    }
                                    Err(e) => {
                                        let _ = tx.send(BgEvent::Toast(e, true));
                                    }
                                }
                                c.request_repaint();
                            });
                        }
                        if ui.add(primary_btn(strings.save)).clicked() {
                            self.persist_config(ctx, self.cfg_draft.clone());
                            self.push_toast("Saved Discord alert settings", false);
                        }
                    });
                }
                SettingsTab::Logs => {
                    self.render_daily_report_section(ui, accent);
                    ui.add_space(6.0);
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        let filter_lbl = if self.log_filter_account.is_empty() {
                            if crate::i18n::is_en(&self.cfg.language) {
                                "All Accounts".to_string()
                            } else {
                                "ทุกบัญชี".to_string()
                            }
                        } else {
                            self.log_filter_account.clone()
                        };
                        egui::ComboBox::from_id_salt("logs_acc_filter")
                            .selected_text(filter_lbl)
                            .width(140.0)
                            .show_ui(ui, |ui| {
                                let all_txt = if crate::i18n::is_en(&self.cfg.language) {
                                    "All Accounts"
                                } else {
                                    "ทุกบัญชี"
                                };
                                ui.selectable_value(&mut self.log_filter_account, String::new(), all_txt);
                                for acc in &self.snapshot.accounts {
                                    ui.selectable_value(
                                        &mut self.log_filter_account,
                                        acc.label.clone(),
                                        &acc.label,
                                    );
                                }
                            });
                        if ui.button(strings.clear_logs).clicked() {
                            self.ctrl.clear_logs();
                        }
                    });
                    let filtered_lines: Vec<String> = self
                        .ctrl
                        .logs()
                        .into_iter()
                        .filter(|line| {
                            if self.log_filter_account.is_empty() {
                                true
                            } else {
                                line.contains(&format!("[{}]", self.log_filter_account))
                            }
                        })
                        .collect();
                    let logs_text = filtered_lines.join("\n");
                    ui.horizontal(|ui| {
                        if ui.button(strings.copy_logs).clicked() {
                            ctx.copy_text(logs_text.clone());
                            self.push_toast("Copied logs to clipboard", false);
                        }
                        if ui.button(strings.open_log_folder).clicked() {
                            if let Some(dir) = self.ctrl.log_dir_path() {
                                let _ = Command::new("explorer").arg(dir).spawn();
                            }
                        }
                    });
                    egui::ScrollArea::vertical().id_salt("logs_term").max_height(430.0).show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut logs_text.as_str())
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY),
                        );
                    });
                }
            }
        });
    }

    fn render_account_modal(&mut self, ctx: &egui::Context, _accent: Color32) {
        if !self.acc_modal.open {
            return;
        }
        let strings = tr(&self.cfg.language);
        let mut open_flag = self.acc_modal.open;
        let mut close_after = false;
        let title = if self.acc_modal.editing_id.is_some() {
            "Edit Account & Policy"
        } else {
            "Add Roblox Account"
        };

        egui::Window::new(title)
            .open(&mut open_flag)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(500.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.acc_modal.tab, AccountModalTab::QuickLogin, "Quick Login (6-digit)");
                    ui.selectable_value(&mut self.acc_modal.tab, AccountModalTab::CookieInfo, "Cookie / Info");
                    ui.selectable_value(&mut self.acc_modal.tab, AccountModalTab::Policy, "Game & Rejoin Policy");
                });
                ui.separator();

                match self.acc_modal.tab {
                    AccountModalTab::QuickLogin => {
                        if let Some(sess) = self.acc_modal.ql_session.clone() {
                            ui.vertical_centered(|ui| {
                                ui.label("Enter this 6-character code at Roblox Quick Login:");
                                ui.label(RichText::new(&sess.code).size(30.0).strong().monospace().color(Color32::WHITE));
                            });
                            ui.horizontal(|ui| {
                                if ui.button("Copy Code").clicked() {
                                    ctx.copy_text(sess.code.clone());
                                    self.push_toast("Copied Quick Login code", false);
                                }
                                if ui.button("Open Confirm Page").clicked() {
                                    let _ = Command::new("cmd").args(["/c", "start", "", QUICK_LOGIN_CONFIRM_URL]).spawn();
                                }
                                if ui.button("New Code").clicked() {
                                    self.start_quick_login(ctx);
                                }
                            });
                        } else if ui.button("Generate Quick Login Code").clicked() {
                            self.start_quick_login(ctx);
                        }
                        ui.add_space(6.0);
                        ui.label(&self.acc_modal.ql_status_text);
                        if !self.acc_modal.ql_error.is_empty() {
                            ui.colored_label(Color32::LIGHT_RED, &self.acc_modal.ql_error);
                        }
                    }
                    AccountModalTab::CookieInfo => {
                        if !self.acc_modal.verified_hint.is_empty() {
                            ui.label(RichText::new(&self.acc_modal.verified_hint).color(Color32::LIGHT_GREEN));
                        }
                        ui.label("Alias (optional)");
                        ui.text_edit_singleline(&mut self.acc_modal.alias);
                        ui.label("Group Tag (optional)");
                        ui.text_edit_singleline(&mut self.acc_modal.group_tag);
                        ui.checkbox(&mut self.acc_modal.enabled, "Enable in Active Auto-Rejoin");
                        ui.label(".ROBLOSECURITY Cookie");
                        ui.add(egui::TextEdit::multiline(&mut self.acc_modal.cookie_input).password(true).desired_rows(3).desired_width(f32::INFINITY));

                        if !self.acc_modal.error_text.is_empty() {
                            ui.colored_label(Color32::LIGHT_RED, &self.acc_modal.error_text);
                        }
                        ui.add_space(6.0);
                        if ui.add_enabled(!self.acc_modal.busy, primary_btn("Verify & Save")).clicked() {
                            let clean = normalize_cookie(&self.acc_modal.cookie_input);
                            if clean.is_empty() && self.acc_modal.editing_id.is_none() {
                                self.acc_modal.error_text = "Cookie cannot be empty".to_string();
                            } else {
                                self.acc_modal.busy = true;
                                self.acc_modal.error_text.clear();
                                let auth = self.auth.clone();
                                let store = self.store.clone();
                                let ctrl = Arc::clone(&self.ctrl);
                                let tx = self.tx.clone();
                                let c = ctx.clone();
                                let edit_id = self.acc_modal.editing_id.clone();
                                let alias = self.acc_modal.alias.trim().to_string();
                                let group_tag = self.acc_modal.group_tag.trim().to_string();
                                let enabled = self.acc_modal.enabled;
                                let (dg, tg, cd, jt, mr, pr) = self.build_policy_tuple();
                                let preset_id = if self.acc_modal.preset_id == "__custom__" {
                                    String::new()
                                } else {
                                    self.acc_modal.preset_id.clone()
                                };
                                let join_mode = self.acc_modal.join_mode.clone();
                                let place_ov = self.acc_modal.place_override.trim().to_string();
                                let ps_ov = self.acc_modal.ps_override.trim().to_string();
                                let job_id = self.acc_modal.job_id.trim().to_string();

                                thread::spawn(move || {
                                    let res = (|| {
                                        let mut prof = if let Some(ref eid) = edit_id {
                                            store.load().into_iter().find(|a| &a.account_id == eid).unwrap_or_default()
                                        } else {
                                            AccountProfile::default()
                                        };
                                        if !clean.is_empty() {
                                            let user = auth.fetch_authenticated_user(&clean).map_err(|e| e.to_string())?;
                                            prof.username = user.name;
                                            prof.display_name = user.display_name;
                                            prof.user_id = user.id;
                                            prof.encrypted_cookie = store.encrypt_cookie(&clean)?;
                                        }
                                        prof.alias = alias;
                                        prof.group_tag = group_tag;
                                        prof.enabled = enabled;
                                        prof.game_preset_id = preset_id;
                                        prof.join_mode = join_mode;
                                        prof.place_id = place_ov;
                                        prof.private_server_url = ps_ov;
                                        prof.job_id = job_id;
                                        prof.disconnect_grace_sec = dg;
                                        prof.teleport_grace_sec = tg;
                                        prof.relaunch_cooldown_sec = cd;
                                        prof.join_timeout_sec = jt;
                                        prof.max_retries = mr;
                                        prof.periodic_restart_min = pr;
                                        let lbl = prof.label();
                                        store.upsert(prof)?;
                                        let snap = ctrl.reload_accounts_from_store();
                                        Ok((format!("Saved account {lbl}"), snap))
                                    })();
                                    let _ = tx.send(BgEvent::CookieSaved(res));
                                    c.request_repaint();
                                });
                            }
                        }
                    }
                    AccountModalTab::Policy => {
                        ui.horizontal(|ui| {
                            ui.label("Game Preset:");
                            let lbl = if self.acc_modal.preset_id == "__custom__" {
                                strings.custom_game.to_string()
                            } else {
                                self.cfg
                                    .game_presets
                                    .iter()
                                    .find(|p| p.preset_id == self.acc_modal.preset_id)
                                    .map(|p| format!("{} ({})", p.name, p.place_id))
                                    .unwrap_or_else(|| strings.custom_game.to_string())
                            };
                            egui::ComboBox::from_id_salt("modal_preset_combo")
                                .selected_text(lbl)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.acc_modal.preset_id, "__custom__".to_string(), strings.custom_game);
                                    for p in &self.cfg.game_presets {
                                        ui.selectable_value(&mut self.acc_modal.preset_id, p.preset_id.clone(), format!("{} ({})", p.name, p.place_id));
                                    }
                                });
                        });

                        ui.horizontal(|ui| {
                            ui.label("Join Mode:");
                            for jm in ["auto", "public", "private", "job"] {
                                ui.selectable_value(&mut self.acc_modal.join_mode, jm.to_string(), jm);
                            }
                        });

                        egui::Grid::new("policy_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                            ui.label("Place ID override:");
                            ui.text_edit_singleline(&mut self.acc_modal.place_override);
                            ui.end_row();
                            ui.label("VIP Server override:");
                            ui.text_edit_singleline(&mut self.acc_modal.ps_override);
                            ui.end_row();
                            if self.acc_modal.join_mode == "job" {
                                ui.label("Job ID:");
                                ui.text_edit_singleline(&mut self.acc_modal.job_id);
                                ui.end_row();
                            }
                            ui.label("Disconnect Grace (s):");
                            ui.text_edit_singleline(&mut self.acc_modal.disc_grace)
                                .on_hover_text(timing_help(&self.cfg.language, "disconnect_grace"));
                            ui.end_row();
                            ui.label("Teleport Grace (s):");
                            ui.text_edit_singleline(&mut self.acc_modal.tp_grace)
                                .on_hover_text(timing_help(&self.cfg.language, "teleport_grace"));
                            ui.end_row();
                            ui.label("Cooldown (s):");
                            ui.text_edit_singleline(&mut self.acc_modal.cooldown)
                                .on_hover_text(timing_help(&self.cfg.language, "relaunch_cooldown"));
                            ui.end_row();
                            ui.label("Join Timeout (s):");
                            ui.text_edit_singleline(&mut self.acc_modal.join_timeout)
                                .on_hover_text(timing_help(&self.cfg.language, "join_timeout"));
                            ui.end_row();
                            ui.label("Max Retries (0=unlim):");
                            ui.text_edit_singleline(&mut self.acc_modal.max_retries)
                                .on_hover_text(timing_help(&self.cfg.language, "max_retries"));
                            ui.end_row();
                            ui.label("Periodic Restart (min):");
                            ui.text_edit_singleline(&mut self.acc_modal.periodic_min)
                                .on_hover_text(timing_help(&self.cfg.language, "periodic_restart"));
                            ui.end_row();
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(if is_en(&self.cfg.language) {
                                "Tip: Leave grace/cooldown/timeout blank to inherit global settings. Hover any field for guidance."
                            } else {
                                "คำแนะนำ: เว้นว่างช่อง grace/cooldown/timeout เพื่อใช้ค่าหลักของระบบ (ชี้เมาส์บนช่องกรอกเพื่อดูคำอธิบายภาษาไทย)"
                            })
                            .size(11.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                        );

                        if self.acc_modal.editing_id.is_some() {
                            ui.add_space(8.0);
                            if ui.add(primary_btn(strings.save)).clicked() {
                                if let Some(ref eid) = self.acc_modal.editing_id {
                                    let mut list = self.store.load();
                                    let (dg, tg, cd, jt, mr, pr) = self.build_policy_tuple();
                                    if let Some(prof) = list.iter_mut().find(|a| &a.account_id == eid) {
                                        prof.alias = self.acc_modal.alias.trim().to_string();
                                        prof.group_tag = self.acc_modal.group_tag.trim().to_string();
                                        prof.enabled = self.acc_modal.enabled;
                                        prof.game_preset_id = if self.acc_modal.preset_id == "__custom__" {
                                            String::new()
                                        } else {
                                            self.acc_modal.preset_id.clone()
                                        };
                                        prof.join_mode = self.acc_modal.join_mode.clone();
                                        prof.place_id = self.acc_modal.place_override.trim().to_string();
                                        prof.private_server_url = self.acc_modal.ps_override.trim().to_string();
                                        prof.job_id = self.acc_modal.job_id.trim().to_string();
                                        prof.disconnect_grace_sec = dg;
                                        prof.teleport_grace_sec = tg;
                                        prof.relaunch_cooldown_sec = cd;
                                        prof.join_timeout_sec = jt;
                                        prof.max_retries = mr;
                                        prof.periodic_restart_min = pr;
                                    }
                                    let _ = self.store.save(&list);
                                    self.snapshot = self.ctrl.reload_accounts_from_store();
                                    self.push_toast("Saved account policy", false);
                                    close_after = true;
                                }
                            }
                        }
                    }
                }
            });

        if close_after {
            open_flag = false;
        }
        if !open_flag && self.acc_modal.open {
            if let Some(prev) = self.acc_modal.ql_session.take() {
                let auth = self.auth.clone();
                thread::spawn(move || auth.cancel_quick_login(&prev.code, &prev.private_key));
            }
            self.acc_modal.open = false;
        }
    }

    fn render_wizard_modal(&mut self, ctx: &egui::Context, _accent: Color32) {
        if !self.wizard.open {
            return;
        }
        let mut open_flag = self.wizard.open;
        egui::Window::new(format!("Rainblox Setup ({}/3)", self.wizard.step))
            .open(&mut open_flag)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(470.0)
            .show(ctx, |ui| {
                match self.wizard.step {
                    1 => {
                        ui.label(RichText::new("1. Language, Density & Accent Theme").strong());
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut self.wizard.language, "th".to_string(), "ไทย (Thai)");
                            ui.selectable_value(&mut self.wizard.language, "en".to_string(), "English");
                        });
                        ui.horizontal(|ui| {
                            for d in ["card", "compact", "list"] {
                                ui.selectable_value(&mut self.wizard.density, d.to_string(), d);
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            for th in ["emerald", "violet", "sky", "amber", "mono"] {
                                ui.selectable_value(&mut self.wizard.theme, th.to_string(), th);
                            }
                        });
                        ui.add_space(10.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(primary_btn("Next ->")).clicked() {
                                self.wizard.step = 2;
                            }
                        });
                    }
                    2 => {
                        ui.label(RichText::new("2. Default Target Game").strong());
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut self.wizard.game_input).hint_text("Place ID or Roblox URL"));
                            if ui.add_enabled(!self.wizard.lookup_busy, egui::Button::new("Lookup")).clicked() {
                                if let Ok((pid, _)) = parse_target_override(&self.wizard.game_input, &self.cfg.place_id) {
                                    self.wizard.lookup_busy = true;
                                    let auth = self.auth.clone();
                                    let tx = self.tx.clone();
                                    let c = ctx.clone();
                                    thread::spawn(move || {
                                        let res = auth.fetch_game_info(&pid);
                                        let _ = tx.send(BgEvent::GameLookupResult(true, res));
                                        c.request_repaint();
                                    });
                                }
                            }
                        });
                        ui.label(format!("{} (PlaceId: {})", self.wizard.game_info.name, self.wizard.game_info.place_id));
                        ui.label("VIP Server URL / Code (optional)");
                        ui.text_edit_singleline(&mut self.wizard.ps_url);
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.button("<- Back").clicked() {
                                self.wizard.step = 1;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add(primary_btn("Next ->")).clicked() {
                                    self.wizard.step = 3;
                                }
                            });
                        });
                    }
                    _ => {
                        ui.label(RichText::new("3. Ready to Launch").strong());
                        ui.checkbox(&mut self.wizard.multi_instance, "Enable Multi-Instance automatically");
                        ui.label(format!("Multi-Instance: {}", self.snapshot.multi_lock_status));
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.button("<- Back").clicked() {
                                self.wizard.step = 2;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add(primary_btn("Finish & Add Account")).clicked() {
                                    let next = self.apply_wizard_to_config();
                                    self.persist_config(ctx, next);
                                    self.wizard.open = false;
                                    self.open_add_modal(ctx, AccountModalTab::QuickLogin, None);
                                }
                                if ui.button("Finish").clicked() {
                                    let next = self.apply_wizard_to_config();
                                    self.persist_config(ctx, next);
                                    self.wizard.open = false;
                                }
                            });
                        });
                    }
                }
            });
        if !open_flag {
            self.wizard.open = false;
        }
    }

    fn apply_wizard_to_config(&self) -> AppConfig {
        let mut next = self.cfg.clone();
        next.setup_completed = true;
        next.language = self.wizard.language.clone();
        next.view_density = self.wizard.density.clone();
        next.accent_theme = self.wizard.theme.clone();
        next.place_id = self.wizard.game_info.place_id.clone();
        next.game_name = self.wizard.game_info.name.clone();
        if !self.wizard.game_info.universe_id.is_empty() {
            next.universe_id = self.wizard.game_info.universe_id.clone();
        }
        next.private_server_url = self.wizard.ps_url.trim().to_string();
        next.enable_multi_instance = self.wizard.multi_instance;
        if let Some(p) = next.game_presets.iter_mut().find(|p| p.place_id == next.place_id) {
            p.name = next.game_name.clone();
            p.private_server_url = next.private_server_url.clone();
        } else {
            next.game_presets.insert(
                0,
                GamePreset {
                    preset_id: format!("preset_{}", next.place_id),
                    name: next.game_name.clone(),
                    place_id: next.place_id.clone(),
                    universe_id: next.universe_id.clone(),
                    icon_url: String::new(),
                    private_server_url: next.private_server_url.clone(),
                },
            );
        }
        next
    }

    fn render_confirm_dialogs(&mut self, ctx: &egui::Context) {
        let strings = tr(&self.cfg.language);
        if let Some((acc_id, label)) = self.confirm_delete_id.clone() {
            let mut open = true;
            egui::Window::new("Delete Account")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(format!("Remove account '{label}' from Rainblox?"));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(strings.cancel).clicked() {
                            self.confirm_delete_id = None;
                        }
                        if ui.add(egui::Button::new(RichText::new(strings.confirm).color(Color32::WHITE)).fill(Color32::from_rgb(185, 28, 28))).clicked() {
                            let _ = self.store.remove(&acc_id);
                            self.selected_ids.remove(&acc_id);
                            self.snapshot = self.ctrl.reload_accounts_from_store();
                            self.confirm_delete_id = None;
                            self.push_toast("Removed account", false);
                        }
                    });
                });
            if !open {
                self.confirm_delete_id = None;
            }
        }

        if self.confirm_unlock_multi {
            let mut open = true;
            egui::Window::new("Unlock Multi-Instance")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label("Roblox is holding the singleton mutex. Close all Roblox windows to unlock multi-instance?");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(strings.cancel).clicked() {
                            self.confirm_unlock_multi = false;
                        }
                        if ui.add(primary_btn(strings.confirm)).clicked() {
                            let _ = crate::win32::kill_all_roblox_processes();
                            thread::sleep(Duration::from_millis(600));
                            let (st, _) = self.multi_guard.acquire();
                            self.snapshot = self.ctrl.refresh_now();
                            self.confirm_unlock_multi = false;
                            self.push_toast(format!("Multi-instance: {st}"), st == "BLOCKED");
                        }
                    });
                });
            if !open {
                self.confirm_unlock_multi = false;
            }
        }
    }
}

fn install_thai_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        ("thai_leelawui", r"C:\Windows\Fonts\leelawui.ttf"),
        ("thai_tahoma", r"C:\Windows\Fonts\tahoma.ttf"),
        ("win_segoeui", r"C:\Windows\Fonts\segoeui.ttf"),
        ("win_seguisym", r"C:\Windows\Fonts\seguisym.ttf"),
    ];
    let mut inserted_names: Vec<String> = Vec::new();
    let mut has_thai = false;
    for (name, path) in candidates {
        if has_thai && name == "thai_tahoma" {
            continue;
        }
        if let Ok(bytes) = fs::read(path) {
            fonts
                .font_data
                .insert(name.to_owned(), FontData::from_owned(bytes));
            inserted_names.push(name.to_owned());
            if name.starts_with("thai_") {
                has_thai = true;
            }
        }
    }
    if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
        for (idx, name) in inserted_names.iter().enumerate() {
            fam.insert(idx, name.clone());
        }
    }
    if let Some(fam) = fonts.families.get_mut(&FontFamily::Monospace) {
        for name in inserted_names {
            fam.push(name);
        }
    }
    ctx.set_fonts(fonts);
}

fn accent_color(theme: &str) -> Color32 {
    match theme {
        "violet" => Color32::from_rgb(167, 139, 250),
        "sky" => Color32::from_rgb(56, 189, 248),
        "amber" => Color32::from_rgb(251, 191, 36),
        "mono" => Color32::from_rgb(228, 228, 231),
        _ => Color32::from_rgb(34, 197, 94),
    }
}

fn apply_style(ctx: &egui::Context, theme: &str) {
    let accent = accent_color(theme);
    let mut style = (*ctx.style()).clone();
    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(19.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(13.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(13.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(11.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::new(12.0, FontFamily::Monospace),
    );
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.scroll.bar_width = 6.0;

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::from_rgb(10, 12, 17);
    visuals.window_fill = Color32::from_rgb(20, 24, 34);
    visuals.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 68));
    visuals.window_rounding = Rounding::same(10.0);
    visuals.extreme_bg_color = Color32::from_rgb(17, 21, 32);
    visuals.faint_bg_color = Color32::from_rgb(16, 20, 30);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 65);
    visuals.selection.stroke = Stroke::new(1.0_f32, accent);

    visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(20, 24, 34);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(36, 42, 56));
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(176, 186, 204));
    visuals.widgets.noninteractive.rounding = Rounding::same(7.0);

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(24, 29, 41);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(40, 48, 66));
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(220, 228, 240));
    visuals.widgets.inactive.rounding = Rounding::same(7.0);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(32, 39, 54);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(62, 75, 102));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.rounding = Rounding::same(7.0);

    visuals.widgets.active.bg_fill = Color32::from_rgb(40, 48, 66);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.rounding = Rounding::same(7.0);

    visuals.widgets.open.bg_fill = Color32::from_rgb(30, 36, 50);
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, accent);
    visuals.widgets.open.rounding = Rounding::same(7.0);

    style.visuals = visuals;
    ctx.set_style(style);
}

fn tint_dark(base: Color32, tint: Color32, alpha: f32) -> Color32 {
    let a = alpha.clamp(0.0, 1.0);
    let mix = |b: u8, t: u8| -> u8 {
        ((b as f32) * (1.0 - a) + (t as f32) * a).round().clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(mix(base.r(), tint.r()), mix(base.g(), tint.g()), mix(base.b(), tint.b()))
}

fn paint_dot(ui: &mut egui::Ui, color: Color32, radius: f32) {
    let size = Vec2::splat(radius * 2.0 + 4.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}

fn paint_brand_emblem(ui: &mut egui::Ui, accent: Color32) {
    let size = Vec2::splat(34.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let p = ui.painter();
    let bg = tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.16);
    let stroke = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 115);
    p.circle_filled(rect.center(), 16.0, bg);
    p.circle_stroke(rect.center(), 16.0, Stroke::new(1.0_f32, stroke));
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "R",
        egui::FontId::new(15.0, FontFamily::Proportional),
        accent,
    );
}

fn drag_grip_handle(ui: &mut egui::Ui, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(18.0, 28.0), egui::Sense::drag());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() || resp.dragged() {
            p.rect_filled(rect, Rounding::same(5.0), Color32::from_rgb(32, 39, 54));
        }
        let dot_color = if resp.hovered() || resp.dragged() {
            Color32::from_rgb(176, 188, 210)
        } else {
            color
        };
        let cx = rect.center().x;
        let cy = rect.center().y;
        for row in [-4.0_f32, 0.0, 4.0] {
            for col in [-2.2_f32, 2.2] {
                p.circle_filled(egui::pos2(cx + col, cy + row), 1.25, dot_color);
            }
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::Grab)
}

fn paint_search_icon(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let c = egui::pos2(rect.left() + 5.5, rect.top() + 5.5);
        p.circle_stroke(c, 4.0, Stroke::new(1.4_f32, color));
        p.line_segment(
            [egui::pos2(c.x + 2.9, c.y + 2.9), egui::pos2(rect.right() - 1.5, rect.bottom() - 1.5)],
            Stroke::new(1.5_f32, color),
        );
    }
}

fn paint_vec_icon(p: &egui::Painter, rect: egui::Rect, kind: &str, color: Color32) {
    let c = rect.center();
    match kind {
        "play" => {
            let pts = vec![
                egui::pos2(c.x - 3.0, c.y - 4.0),
                egui::pos2(c.x + 4.0, c.y),
                egui::pos2(c.x - 3.0, c.y + 4.0),
            ];
            p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        "stop" => {
            let r = egui::Rect::from_center_size(c, Vec2::splat(7.5));
            p.rect_filled(r, Rounding::same(1.5), color);
        }
        "grid" => {
            let s = 3.6;
            let g = 1.6;
            for dx in [-1.0_f32, 1.0] {
                for dy in [-1.0_f32, 1.0] {
                    let center = egui::pos2(c.x + dx * (s * 0.5 + g * 0.5), c.y + dy * (s * 0.5 + g * 0.5));
                    p.rect_stroke(
                        egui::Rect::from_center_size(center, Vec2::splat(s)),
                        Rounding::same(1.0),
                        Stroke::new(1.2_f32, color),
                    );
                }
            }
        }
        "focus" => {
            p.rect_stroke(
                egui::Rect::from_center_size(c, Vec2::splat(8.0)),
                Rounding::same(1.5),
                Stroke::new(1.3_f32, color),
            );
            p.circle_filled(c, 1.8, color);
        }
        _ => {}
    }
}

fn paint_snap_card(
    ui: &mut egui::Ui,
    mode_id: &str,
    label: &str,
    selected: bool,
    accent: Color32,
) -> egui::Response {
    let desired = Vec2::new(58.0, 48.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bg = if selected {
            tint_dark(Color32::from_rgb(20, 24, 34), accent, 0.18)
        } else if resp.hovered() {
            Color32::from_rgb(36, 42, 56)
        } else {
            Color32::from_rgb(28, 33, 44)
        };
        let border = if selected {
            Stroke::new(1.5_f32, accent)
        } else {
            Stroke::new(1.0_f32, Color32::from_rgb(56, 65, 84))
        };
        p.rect(rect, Rounding::same(6.0), bg, border);

        let inner = egui::Rect::from_min_max(
            rect.min + Vec2::new(6.0, 5.0),
            rect.max - Vec2::new(6.0, 16.0),
        );
        let zones = snap_zone_normalized_rects(mode_id, 4);
        let cell_fill = if selected {
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 145)
        } else {
            Color32::from_rgb(86, 95, 114)
        };
        let cell_stroke = Stroke::new(
            1.0_f32,
            if selected { accent } else { Color32::from_rgb(138, 148, 168) },
        );
        for (zx, zy, zw, zh) in zones {
            let gap = 1.5_f32;
            let zr = egui::Rect::from_min_max(
                egui::pos2(inner.left() + zx * inner.width() + gap, inner.top() + zy * inner.height() + gap),
                egui::pos2(inner.left() + (zx + zw) * inner.width() - gap, inner.top() + (zy + zh) * inner.height() - gap),
            );
            p.rect(zr, Rounding::same(2.0), cell_fill, cell_stroke);
        }
        p.text(
            egui::pos2(rect.center().x, rect.bottom() - 8.5),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::new(10.0, FontFamily::Proportional),
            if selected { Color32::WHITE } else { Color32::from_rgb(185, 195, 212) },
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn paint_snap_monitor_preview(
    ui: &mut egui::Ui,
    mode_id: &str,
    gap_px: i32,
    mon_w: i32,
    mon_h: i32,
    accounts: &[AccountSnapshot],
    rect_drafts: &HashMap<String, Option<AccountWindowRect>>,
    accent: Color32,
) {
    let w = ui.available_width().clamp(260.0, 390.0);
    let h = (w * 0.44).clamp(110.0, 155.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect(
        rect,
        Rounding::same(8.0),
        Color32::from_rgb(12, 15, 22),
        Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 70)),
    );
    let inner = rect.shrink(6.0);

    // Separate custom per-account rects vs auto/snap-zone accounts
    let mut ordered_accs: Vec<&AccountSnapshot> = accounts.iter().filter(|a| a.enabled).collect();
    if ordered_accs.is_empty() {
        ordered_accs = accounts.iter().collect();
    }
    let mut custom_entries: Vec<(&AccountSnapshot, AccountWindowRect)> = Vec::new();
    let mut snap_accs: Vec<&AccountSnapshot> = Vec::new();
    for acc in &ordered_accs {
        let r_opt = rect_drafts
            .get(&acc.account_id)
            .cloned()
            .unwrap_or_else(|| acc.window_rect.clone());
        if let Some(r) = r_opt {
            custom_entries.push((acc, r));
        } else {
            snap_accs.push(acc);
        }
    }

    // Draw snap zones for accounts without custom rect
    if mode_id != "custom_size" {
        let mut zone_labels: HashMap<usize, String> = HashMap::new();
        let mut used = HashSet::new();
        for acc in &snap_accs {
            if let Some(s) = acc.window_slot {
                let z = s.saturating_sub(1);
                used.insert(z);
                zone_labels.entry(z).or_insert_with(|| acc.label.clone());
            }
        }
        let mut next_auto = 0usize;
        for acc in &snap_accs {
            if acc.window_slot.is_none() {
                while used.contains(&next_auto) {
                    next_auto += 1;
                }
                used.insert(next_auto);
                zone_labels.insert(next_auto, acc.label.clone());
                next_auto += 1;
            }
        }

        let zones = snap_zone_normalized_rects(mode_id, snap_accs.len().max(2));
        let vgap = (gap_px as f32 * 0.25).clamp(1.5, 6.0);
        for (idx, (zx, zy, zw, zh)) in zones.into_iter().enumerate() {
            let zr = egui::Rect::from_min_max(
                egui::pos2(inner.left() + zx * inner.width() + vgap, inner.top() + zy * inner.height() + vgap),
                egui::pos2(inner.left() + (zx + zw) * inner.width() - vgap, inner.top() + (zy + zh) * inner.height() - vgap),
            );
            let assigned = zone_labels.get(&idx);
            let fill = if assigned.is_some() {
                tint_dark(Color32::from_rgb(16, 22, 34), accent, 0.20)
            } else {
                Color32::from_rgb(20, 24, 34)
            };
            let stroke = Stroke::new(
                1.0_f32,
                if assigned.is_some() {
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 140)
                } else {
                    Color32::from_rgb(46, 54, 72)
                },
            );
            p.rect(zr, Rounding::same(4.0), fill, stroke);
            let title = match assigned {
                Some(lbl) => format!("#{} {}", idx + 1, lbl),
                None => format!("#{}", idx + 1),
            };
            p.with_clip_rect(zr.shrink(2.0)).text(
                zr.center(),
                egui::Align2::CENTER_CENTER,
                title,
                egui::FontId::new(10.0, FontFamily::Proportional),
                if assigned.is_some() { Color32::WHITE } else { Color32::from_rgb(120, 132, 152) },
            );
        }
    }

    // Draw custom per-account rects overlaid with amber/cyan highlights (and detect overlaps)
    let mw = mon_w.max(320) as f32;
    let mh = mon_h.max(240) as f32;
    let mut custom_screen_rects: Vec<egui::Rect> = Vec::with_capacity(custom_entries.len());
    for (_, r) in &custom_entries {
        let nx = (r.x.max(0) as f32 / mw).clamp(0.0, 0.95);
        let ny = (r.y.max(0) as f32 / mh).clamp(0.0, 0.95);
        let nw = (r.width.max(100) as f32 / mw).clamp(0.08, 1.0 - nx);
        let nh = (r.height.max(100) as f32 / mh).clamp(0.08, 1.0 - ny);
        custom_screen_rects.push(egui::Rect::from_min_max(
            egui::pos2(inner.left() + nx * inner.width(), inner.top() + ny * inner.height()),
            egui::pos2(inner.left() + (nx + nw) * inner.width(), inner.top() + (ny + nh) * inner.height()),
        ));
    }
    for (i, ((acc, r), cr)) in custom_entries.iter().zip(custom_screen_rects.iter()).enumerate() {
        let overlaps = custom_screen_rects
            .iter()
            .enumerate()
            .any(|(j, other)| i != j && cr.intersects(*other));
        let fill = if overlaps {
            Color32::from_rgba_unmultiplied(245, 158, 11, 70)
        } else {
            Color32::from_rgba_unmultiplied(56, 189, 248, 70)
        };
        let border_col = if overlaps {
            Color32::from_rgb(251, 191, 36)
        } else {
            Color32::from_rgb(56, 189, 248)
        };
        p.rect(*cr, Rounding::same(4.0), fill, Stroke::new(1.5_f32, border_col));
        p.with_clip_rect(cr.shrink(2.0)).text(
            cr.center(),
            egui::Align2::CENTER_CENTER,
            format!("{}\n{}x{}", acc.label, r.width, r.height),
            egui::FontId::new(9.5, FontFamily::Proportional),
            Color32::WHITE,
        );
    }
}

fn status_pill(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32, dot: Color32) {
    let font = egui::FontId::new(11.0, FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let pad_x = 9.0;
    let dot_r = 3.0;
    let gap = 5.0;
    let desired = Vec2::new(pad_x * 2.0 + dot_r * 2.0 + gap + galley.size().x, 22.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, Rounding::same(11.0), bg);
        let dot_c = egui::pos2(rect.left() + pad_x + dot_r, rect.center().y);
        p.circle_filled(dot_c, dot_r, dot);
        let txt_pos = egui::pos2(
            dot_c.x + dot_r + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        p.galley(txt_pos, galley, fg);
    }
}

fn filter_tab_btn(ui: &mut egui::Ui, label: &str, selected: bool, accent: Color32) -> egui::Response {
    let bg = if selected {
        tint_dark(Color32::from_rgb(16, 20, 30), accent, 0.16)
    } else {
        Color32::TRANSPARENT
    };
    let fg = if selected { accent } else { Color32::from_rgb(203, 213, 225) };
    let font = egui::FontId::new(12.5, FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let desired = Vec2::new(galley.size().x + 18.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let paint_bg = if selected {
            bg
        } else if resp.hovered() {
            Color32::from_rgb(28, 34, 48)
        } else {
            bg
        };
        ui.painter().rect_filled(rect, Rounding::same(6.0), paint_bg);
        let pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(pos, galley, fg);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn icon_text_btn(
    ui: &mut egui::Ui,
    kind: &str,
    label: &str,
    fill: Color32,
    text_color: Color32,
    stroke: Stroke,
    small: bool,
) -> egui::Response {
    let font = egui::FontId::new(if small { 12.0 } else { 12.5 }, FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, text_color);
    let pad_x = if small { 9.0 } else { 11.0 };
    let icon_w = 10.0;
    let gap = 5.0;
    let h = if small { 22.0 } else { 26.0 };
    let desired = Vec2::new(pad_x * 2.0 + icon_w + gap + galley.size().x, h);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() {
            if fill.r() > 200 && fill.g() > 200 {
                Color32::from_rgb(230, 236, 242)
            } else {
                Color32::from_rgb(
                    fill.r().saturating_add(14),
                    fill.g().saturating_add(14),
                    fill.b().saturating_add(16),
                )
            }
        } else {
            fill
        };
        ui.painter().rect(rect, Rounding::same(6.0), bg, stroke);
        let icon_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + pad_x, rect.center().y - 5.0),
            Vec2::splat(10.0),
        );
        paint_vec_icon(ui.painter(), icon_rect, kind, text_color);
        let txt_pos = egui::pos2(
            icon_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(txt_pos, galley, text_color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn paint_avatar(ui: &mut egui::Ui, label: &str, status_dot: Color32) {
    let size = Vec2::splat(32.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let mut hash: u32 = 2166136261;
    for b in label.as_bytes() {
        hash = hash.wrapping_mul(16777619) ^ (*b as u32);
    }
    let palette = [
        Color32::from_rgb(45, 78, 120),
        Color32::from_rgb(35, 92, 74),
        Color32::from_rgb(92, 58, 118),
        Color32::from_rgb(108, 72, 42),
        Color32::from_rgb(42, 86, 108),
    ];
    let bg = palette[(hash as usize) % palette.len()];
    let p = ui.painter();
    p.circle_filled(rect.center(), 15.0, bg);
    p.circle_stroke(rect.center(), 15.0, Stroke::new(1.0_f32, Color32::from_rgb(65, 76, 98)));
    let ch = label
        .chars()
        .find(|c| !c.is_whitespace())
        .unwrap_or('R')
        .to_uppercase()
        .to_string();
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        ch,
        egui::FontId::new(14.0, FontFamily::Proportional),
        Color32::WHITE,
    );
    let dot_center = rect.right_bottom() - Vec2::splat(4.5);
    p.circle_filled(dot_center, 5.5, Color32::from_rgb(16, 19, 27));
    p.circle_filled(dot_center, 4.0, status_dot);
}

fn pill_status_btn(
    ui: &mut egui::Ui,
    dot_color: Color32,
    text: &str,
    fill: Color32,
    text_color: Color32,
    stroke: Stroke,
) -> egui::Response {
    let font = egui::FontId::new(12.5, FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, text_color);
    let pad_x = 12.0;
    let dot_d = 8.0;
    let gap = 6.0;
    let desired = Vec2::new(pad_x * 2.0 + dot_d + gap + galley.size().x, 28.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bg = if resp.hovered() {
            Color32::from_rgb(
                fill.r().saturating_add(12),
                fill.g().saturating_add(12),
                fill.b().saturating_add(14),
            )
        } else {
            fill
        };
        p.rect(rect, Rounding::same(14.0), bg, stroke);
        let dot_c = egui::pos2(rect.left() + pad_x + dot_d * 0.5, rect.center().y);
        p.circle_filled(dot_c, dot_d * 0.5, dot_color);
        let text_pos = egui::pos2(
            dot_c.x + dot_d * 0.5 + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        p.galley(text_pos, galley, text_color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn lane_drop_zone(
    ui: &mut egui::Ui,
    fill: Color32,
    stroke: Stroke,
    highlight_fill: Color32,
    highlight_stroke: Stroke,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> Option<Arc<String>> {
    let is_dragging = egui::DragAndDrop::has_payload_of_type::<String>(ui.ctx());
    let mut frame = egui::Frame::none()
        .fill(fill)
        .stroke(stroke)
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::same(12.0))
        .begin(ui);
    add_contents(&mut frame.content_ui);
    let response = frame.allocate_space(ui);
    if is_dragging && response.contains_pointer() {
        frame.frame.fill = highlight_fill;
        frame.frame.stroke = highlight_stroke;
    } else {
        frame.frame.fill = fill;
        frame.frame.stroke = stroke;
    }
    frame.paint(ui);
    response.dnd_release_payload::<String>()
}

fn empty_lane_hint(ui: &mut egui::Ui, hint: &str) {
    egui::Frame::none()
        .fill(Color32::from_rgb(16, 20, 28))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(34, 40, 54)))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::symmetric(14.0, 24.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(hint)
                            .size(12.0)
                            .color(Color32::from_rgb(125, 136, 155)),
                    )
                    .wrap(),
                );
            });
        });
}

fn primary_btn(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).strong().color(Color32::BLACK))
        .fill(Color32::WHITE)
        .rounding(Rounding::same(7.0))
}

fn badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(8.0, 2.0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(fg));
        });
}

fn categorize(status: &str, pid: Option<u32>) -> &'static str {
    let running_set = ["IN_GAME", "TELEPORTING", "JOINING", "LAUNCHING", "QUEUED"];
    let att_set = [
        "DISCONNECTED",
        "HOME_APP",
        "NOT_RUNNING",
        "FROZEN",
        "NEED_ADMIN",
        "AUTH_ERROR",
        "OUTDATED_CLIENT",
        "ACCOUNT_RESTRICTED",
        "MAX_RETRIES",
        "RATE_LIMITED",
        "TRAY_ONLY",
        "ERROR_DIALOG",
        "OFFLINE",
        "COOLDOWN",
    ];
    if running_set.contains(&status) || pid.is_some() {
        if att_set.contains(&status) {
            "attention"
        } else {
            "running"
        }
    } else if att_set.contains(&status) {
        "attention"
    } else {
        "idle"
    }
}

fn status_colors(status: &str, accent: Color32) -> (Color32, Color32) {
    match status {
        "IN_GAME" => (tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.18), accent),
        "JOINING" | "LAUNCHING" | "TELEPORTING" | "QUEUED" => {
            (Color32::from_rgb(56, 42, 16), Color32::from_rgb(251, 191, 36))
        }
        "DISCONNECTED" | "NOT_RUNNING" | "FROZEN" | "AUTH_ERROR" | "NEED_ADMIN" | "TRAY_ONLY"
        | "ERROR_DIALOG" | "HOME_APP" | "OUTDATED_CLIENT" | "ACCOUNT_RESTRICTED"
        | "MAX_RETRIES" => {
            (Color32::from_rgb(65, 22, 24), Color32::from_rgb(248, 113, 113))
        }
        "OFFLINE" | "COOLDOWN" | "RATE_LIMITED" | "PAUSED_ALL" => {
            (Color32::from_rgb(55, 42, 18), Color32::from_rgb(251, 191, 36))
        }
        _ => (Color32::from_rgb(35, 39, 49), Color32::LIGHT_GRAY),
    }
}
