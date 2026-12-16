use std::fs;
use std::process::Command;
use std::sync::Arc;
use std::thread;

use eframe::egui::{self, Color32, Margin, RichText, Rounding, Stroke, Vec2};

use crate::accounts::AccountWindowRect;
use crate::backup::{
    export_encrypted_backup_dpapi, export_encrypted_backup_password, import_encrypted_backup_dpapi,
    import_encrypted_backup_password, inspect_backup_envelope, validate_backup_bundle,
    validate_config_safety, validate_raw_import_file, BackupBundle, SafetyLevel,
};
use crate::config::{import_config_json, APP_VERSION};
use crate::diagnostics::{
    build_redacted_feedback_bundle, run_diagnostics, whats_new_entries, DiagStatus,
};
use crate::i18n::{is_en, status_label, tr};
use crate::telemetry::{
    build_daily_report, export_daily_report_csv, export_daily_report_json, list_history_dates,
    load_history_events,
};
use crate::win32::relaunch_as_admin;
use crate::workspaces::WorkspaceManager;

use super::{
    badge, paint_dot, primary_btn, tint_dark, BgEvent, FilterMode, ImportPayload,
    PendingImportReview, RainbloxApp, SafeModePendingAction, SettingsTab,
};

impl RainbloxApp {
    pub(super) fn trigger_diagnostics(&mut self, ctx: &egui::Context) {
        self.diag_busy = true;
        let cfg = self.cfg.clone();
        let snap = self.snapshot.clone();
        let cfg_path = self.config_path.clone();
        let acc_path = self.store.path.clone();
        let log_dir = self.ctrl.log_dir_path();
        let tx = self.tx.clone();
        let c = ctx.clone();
        thread::spawn(move || {
            let rep = run_diagnostics(&cfg, &snap, &cfg_path, &acc_path, log_dir.as_deref());
            let _ = tx.send(BgEvent::DiagnosticsReady(rep));
            c.request_repaint();
        });
    }

    pub(super) fn refresh_daily_report_cache(&mut self) {
        let Some(dir) = self.ctrl.log_dir_path() else {
            return;
        };
        self.report_dates = list_history_dates(&dir);
        if self.selected_report_date.is_empty()
            || !self.report_dates.contains(&self.selected_report_date)
        {
            if let Some(first) = self.report_dates.first() {
                self.selected_report_date = first.clone();
            }
        }
        let events = load_history_events(&dir, &self.selected_report_date);
        self.cached_daily_report = Some(build_daily_report(
            &self.selected_report_date,
            &events,
            &self.snapshot.accounts,
        ));
    }

    pub(super) fn reload_workspaces(&mut self) {
        self.workspaces_cache = self.workspace_mgr.list();
    }

    pub(super) fn render_dashboard_panel(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        accent: Color32,
    ) {
        let en = is_en(&self.cfg.language);
        let in_game_c = self
            .snapshot
            .accounts
            .iter()
            .filter(|a| a.status == "IN_GAME")
            .count();
        let rejoining_c = self
            .snapshot
            .accounts
            .iter()
            .filter(|a| {
                matches!(
                    a.status.as_str(),
                    "LAUNCHING" | "JOINING" | "TELEPORTING" | "QUEUED" | "COOLDOWN"
                )
            })
            .count();
        let paused_c = self
            .snapshot
            .accounts
            .iter()
            .filter(|a| !a.enabled || matches!(a.status.as_str(), "STOPPED" | "DISABLED" | "PAUSED_ALL"))
            .count();
        let err_c = self
            .snapshot
            .accounts
            .iter()
            .filter(|a| {
                matches!(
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
            })
            .count();

        egui::Frame::none()
            .fill(Color32::from_rgb(15, 19, 28))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(35, 43, 60)))
            .rounding(Rounding::same(10.0))
            .inner_margin(Margin::symmetric(12.0, 9.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    paint_dot(ui, accent, 4.0);
                    let title = if en {
                        "Live Dashboard"
                    } else {
                        "ภาพรวมการทำงาน (Dashboard)"
                    };
                    ui.label(RichText::new(title).strong().size(13.5).color(Color32::WHITE));
                    if !self.cfg.active_workspace.is_empty() {
                        badge(
                            ui,
                            &format!("WS: {}", self.cfg.active_workspace),
                            tint_dark(Color32::from_rgb(15, 19, 28), accent, 0.16),
                            accent,
                        );
                    }
                    if self.snapshot.paused_all {
                        badge(
                            ui,
                            if en { "ALL PAUSED" } else { "พักรีจอยน์ทั้งหมดอยู่" },
                            Color32::from_rgb(65, 44, 16),
                            Color32::from_rgb(251, 191, 36),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let toggle_lbl = if self.show_dashboard {
                            if en { "Collapse" } else { "ย่อ" }
                        } else if en {
                            "Expand"
                        } else {
                            "แสดง"
                        };
                        if ui.small_button(toggle_lbl).clicked() {
                            self.show_dashboard = !self.show_dashboard;
                        }
                        if ui
                            .small_button(if en { "Daily Report" } else { "รายงาน CSV/JSON" })
                            .clicked()
                        {
                            self.refresh_daily_report_cache();
                            self.drawer_open = true;
                            self.drawer_tab = SettingsTab::Logs;
                        }
                        if ui
                            .small_button(if en { "Backup" } else { "สำรอง/กู้คืน" })
                            .clicked()
                        {
                            self.backup_modal_open = true;
                        }
                    });
                });

                if !self.show_dashboard {
                    return;
                }

                ui.add_space(7.0);
                let mut click_filter: Option<FilterMode> = None;
                let mut click_only_err: Option<bool> = None;

                ui.columns(4, |cols| {
                    let cards = [
                        (
                            if en { "In Game" } else { "กำลังเข้าเกม / เล่น" },
                            in_game_c,
                            accent,
                            FilterMode::Running,
                            false,
                        ),
                        (
                            if en { "Joining / Rejoining" } else { "กำลังเข้า / รีจอยน์" },
                            rejoining_c,
                            Color32::from_rgb(251, 191, 36),
                            FilterMode::Running,
                            false,
                        ),
                        (
                            if en { "Paused / Idle" } else { "พักใช้งาน / ว่าง" },
                            paused_c,
                            Color32::from_rgb(148, 163, 184),
                            FilterMode::Idle,
                            false,
                        ),
                        (
                            if en { "Errors / Attention" } else { "มีปัญหา / Error" },
                            err_c,
                            Color32::from_rgb(248, 113, 113),
                            FilterMode::Attention,
                            true,
                        ),
                    ];
                    for (idx, (lbl, cnt, col, fmode, only_e)) in cards.into_iter().enumerate() {
                        let resp = cols[idx]
                            .scope(|ui| {
                                egui::Frame::none()
                                    .fill(tint_dark(Color32::from_rgb(20, 24, 34), col, 0.08))
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 70),
                                    ))
                                    .rounding(Rounding::same(8.0))
                                    .inner_margin(Margin::symmetric(10.0, 7.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            paint_dot(ui, col, 3.5);
                                            ui.label(
                                                RichText::new(lbl)
                                                    .size(11.5)
                                                    .color(Color32::from_rgb(190, 200, 216)),
                                            );
                                        });
                                        ui.label(
                                            RichText::new(cnt.to_string())
                                                .size(21.0)
                                                .strong()
                                                .color(col),
                                        );
                                    })
                                    .response
                            })
                            .inner
                            .interact(egui::Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            click_filter = Some(fmode);
                            click_only_err = Some(only_e);
                        }
                    }
                });

                if let Some(f) = click_filter {
                    self.filter = f;
                    self.only_errors_filter = click_only_err.unwrap_or(false);
                }

                ui.add_space(6.0);
                // Resource & Safe Mode summary bar
                let res = &self.snapshot.system_resources;
                let rbx_mb = self.snapshot.total_roblox_ram_mb;
                let active_cnt = self
                    .snapshot
                    .accounts
                    .iter()
                    .filter(|a| {
                        a.pid.is_some()
                            || matches!(
                                a.status.as_str(),
                                "IN_GAME" | "LAUNCHING" | "JOINING" | "TELEPORTING"
                            )
                    })
                    .count();
                ui.horizontal_wrapped(|ui| {
                    let ram_txt = if en {
                        format!(
                            "Roblox RAM: {} MB  |  System Free: {:.1} / {:.1} GB ({}% used)  |  CPU: {} threads",
                            rbx_mb,
                            res.avail_ram_mb as f32 / 1024.0,
                            res.total_ram_mb as f32 / 1024.0,
                            res.ram_used_pct,
                            res.cpu_cores
                        )
                    } else {
                        format!(
                            "RAM Roblox: {} MB  |  เครื่องว่าง: {:.1} / {:.1} GB (ใช้ {}%)  |  CPU: {} threads",
                            rbx_mb,
                            res.avail_ram_mb as f32 / 1024.0,
                            res.total_ram_mb as f32 / 1024.0,
                            res.ram_used_pct,
                            res.cpu_cores
                        )
                    };
                    ui.label(RichText::new(ram_txt).size(11.5).color(Color32::from_rgb(165, 178, 198)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let safe_lbl = if self.cfg.safe_mode_enabled {
                            format!("Safe Mode: {}/{}", active_cnt, self.cfg.safe_mode_max_concurrent)
                        } else if en {
                            "Safe Mode: OFF".to_string()
                        } else {
                            "Safe Mode: ปิด".to_string()
                        };
                        let safe_col = if self.cfg.safe_mode_enabled {
                            accent
                        } else {
                            Color32::from_rgb(148, 163, 184)
                        };
                        badge(
                            ui,
                            &safe_lbl,
                            tint_dark(Color32::from_rgb(15, 19, 28), safe_col, 0.16),
                            safe_col,
                        );
                    });
                });

                // Latest error banner
                if !self.snapshot.latest_error_message.is_empty() {
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(Color32::from_rgb(48, 20, 24))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(138, 45, 45)))
                        .rounding(Rounding::same(7.0))
                        .inner_margin(Margin::symmetric(10.0, 6.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let err_hdr = if en { "Latest Error" } else { "Error ล่าสุด" };
                                ui.label(
                                    RichText::new(format!(
                                        "[{err_hdr} {}] {} ({}): {}",
                                        self.snapshot.latest_error_at,
                                        self.snapshot.latest_error_account_label,
                                        status_label(&self.cfg.language, &self.snapshot.latest_error_status),
                                        self.snapshot.latest_error_message
                                    ))
                                    .size(11.5)
                                    .color(Color32::from_rgb(254, 202, 202)),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui
                                        .small_button(if en { "Diagnose" } else { "ตรวจระบบ" })
                                        .clicked()
                                    {
                                        self.diag_modal_open = true;
                                        self.trigger_diagnostics(ctx);
                                    }
                                    if ui
                                        .small_button(if en { "Filter Errors" } else { "ดูเฉพาะ Error" })
                                        .clicked()
                                    {
                                        self.filter = FilterMode::Attention;
                                        self.only_errors_filter = true;
                                    }
                                });
                            });
                        });
                }
            });
    }

    pub(super) fn render_workspace_modal(&mut self, ctx: &egui::Context, accent: Color32) {
        if !self.workspace_modal_open {
            return;
        }
        let en = is_en(&self.cfg.language);
        let mut open = self.workspace_modal_open;
        let title = if en {
            "Workspaces (Game & Layout Profiles)"
        } else {
            "จัดการ Workspace (ชุดตั้งค่าแยกตามเกม/งาน)"
        };

        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(540.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(if en {
                        "Save game presets, window layouts, and per-account rules into switchable Workspaces (cookies stay untouched)."
                    } else {
                        "บันทึกชุดค่าเกม ตำแหน่งหน้าต่าง และกติกาแต่ละบัญชีเป็นชุด ๆ (ไม่กระทบ Cookie ที่เข้าสู่ระบบไว้)"
                    })
                    .size(11.5)
                    .color(Color32::from_rgb(165, 178, 198)),
                );
                ui.add_space(6.0);

                egui::Frame::none()
                    .fill(Color32::from_rgb(22, 26, 36))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(46, 54, 70)))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::same(10.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(if en { "Save Current as Workspace" } else { "บันทึกค่าปัจจุบันเป็น Workspace ใหม่" }).strong());
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ws_new_name)
                                    .hint_text(if en { "e.g. Anime Adventures, Test Set" } else { "เช่น Anime Adventures, ชุดทดสอบ" })
                                    .desired_width(220.0),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ws_new_desc)
                                    .hint_text(if en { "Description (optional)" } else { "คำอธิบายสั้นๆ (ไม่บังคับ)" })
                                    .desired_width(180.0),
                            );
                            if ui.add(primary_btn(if en { "Save" } else { "บันทึก" })).clicked() {
                                let accs = self.store.load();
                                match self.workspace_mgr.save_workspace(
                                    None,
                                    &self.ws_new_name,
                                    &self.ws_new_desc,
                                    &self.cfg,
                                    &accs,
                                ) {
                                    Ok(ws) => {
                                        let mut next_cfg = self.cfg.clone();
                                        next_cfg.active_workspace = ws.id.clone();
                                        self.persist_config(ctx, next_cfg);
                                        self.ws_new_name.clear();
                                        self.ws_new_desc.clear();
                                        self.reload_workspaces();
                                        self.push_toast(format!("Saved workspace '{}'", ws.name), false);
                                    }
                                    Err(e) => self.push_toast(e, true),
                                }
                            }
                        });
                    });

                ui.add_space(8.0);
                ui.label(RichText::new(if en { "Saved Workspaces" } else { "ชุด Workspace ที่บันทึกไว้" }).strong());
                let list = self.workspaces_cache.clone();
                if list.is_empty() {
                    ui.label(
                        RichText::new(if en { "No workspaces saved yet." } else { "ยังไม่มี Workspace ที่บันทึกไว้" })
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                } else {
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for ws in &list {
                            let is_active = self.cfg.active_workspace == ws.id;
                            egui::Frame::none()
                                .fill(if is_active {
                                    tint_dark(Color32::from_rgb(20, 24, 34), accent, 0.10)
                                } else {
                                    Color32::from_rgb(20, 24, 34)
                                })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if is_active { accent } else { Color32::from_rgb(42, 50, 66) },
                                ))
                                .rounding(Rounding::same(8.0))
                                .inner_margin(Margin::same(8.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new(&ws.name).strong().color(Color32::WHITE));
                                                if is_active {
                                                    badge(
                                                        ui,
                                                        if en { "ACTIVE" } else { "กำลังใช้งาน" },
                                                        tint_dark(Color32::from_rgb(20, 24, 34), accent, 0.2),
                                                        accent,
                                                    );
                                                }
                                            });
                                            let meta = format!(
                                                "{} ({}) • {} accounts • {}",
                                                ws.config.game_name,
                                                ws.config.place_id,
                                                ws.accounts.len(),
                                                ws.updated_at
                                            );
                                            ui.label(RichText::new(meta).size(11.0).color(Color32::from_rgb(156, 163, 175)));
                                            if !ws.description.is_empty() {
                                                ui.label(RichText::new(&ws.description).size(11.0).color(Color32::from_rgb(180, 190, 206)));
                                            }
                                        });
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if ui.small_button(if en { "Delete" } else { "ลบ" }).clicked() {
                                                if let Err(e) = self.workspace_mgr.delete_workspace(&ws.id) {
                                                    self.push_toast(e, true);
                                                } else {
                                                    self.reload_workspaces();
                                                    self.push_toast(format!("Deleted workspace '{}'", ws.name), false);
                                                }
                                            }
                                            if ui.small_button(if en { "Overwrite" } else { "อัปเดตทับ" }).clicked() {
                                                let accs = self.store.load();
                                                if let Ok(updated) = self.workspace_mgr.save_workspace(
                                                    Some(&ws.id),
                                                    &ws.name,
                                                    &ws.description,
                                                    &self.cfg,
                                                    &accs,
                                                ) {
                                                    self.reload_workspaces();
                                                    self.push_toast(format!("Updated workspace '{}'", updated.name), false);
                                                }
                                            }
                                            if ui.add(primary_btn(if en { "Load" } else { "โหลดใช้งาน" })).clicked() {
                                                let current_accs = self.store.load();
                                                let updated_accs = WorkspaceManager::apply_workspace_to_accounts(ws, &current_accs);
                                                if let Err(e) = self.store.save(&updated_accs) {
                                                    self.push_toast(e, true);
                                                } else {
                                                    let mut next_cfg = ws.config.clone();
                                                    next_cfg.active_workspace = ws.id.clone();
                                                    self.persist_config(ctx, next_cfg);
                                                    self.snapshot = self.ctrl.reload_accounts_from_store();
                                                    self.sync_window_rect_drafts();
                                                    self.push_toast(format!("Loaded workspace '{}'", ws.name), false);
                                                }
                                            }
                                        });
                                    });
                                });
                            ui.add_space(5.0);
                        }
                    });
                }
            });
        if !open {
            self.workspace_modal_open = false;
        }
    }

    pub(super) fn render_diagnostics_modal(&mut self, ctx: &egui::Context, accent: Color32) {
        if !self.diag_modal_open {
            return;
        }
        let en = is_en(&self.cfg.language);
        let mut open = self.diag_modal_open;
        let title = if en {
            "System Diagnostics (Roblox, Network, Admin, Paths)"
        } else {
            "ตรวจระบบอัตโนมัติ (Diagnose)"
        };

        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !self.diag_busy,
                            primary_btn(if self.diag_busy {
                                if en { "Checking..." } else { "กำลังตรวจ..." }
                            } else if en {
                                "Re-run Diagnose"
                            } else {
                                "ตรวจใหม่อีกครั้ง"
                            }),
                        )
                        .clicked()
                    {
                        self.trigger_diagnostics(ctx);
                    }
                    if let Some(ref rep) = self.diag_report {
                        if ui
                            .button(if en { "Copy Redacted Report" } else { "คัดลอกผลตรวจ (ปิดข้อมูลลับ)" })
                            .clicked()
                        {
                            let logs = self.ctrl.logs();
                            let bundle = build_redacted_feedback_bundle(
                                "Diagnostics",
                                "",
                                Some(rep),
                                &logs,
                                &self.snapshot,
                            );
                            ctx.copy_text(bundle);
                            self.push_toast("Copied redacted diagnostics", false);
                        }
                    }
                });

                ui.add_space(6.0);
                if let Some(rep) = self.diag_report.clone() {
                    let (sum_bg, sum_fg) = if rep.fail_count > 0 {
                        (Color32::from_rgb(65, 22, 24), Color32::from_rgb(248, 113, 113))
                    } else if rep.warn_count > 0 {
                        (Color32::from_rgb(55, 42, 18), Color32::from_rgb(251, 191, 36))
                    } else {
                        (tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.18), accent)
                    };
                    egui::Frame::none()
                        .fill(sum_bg)
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(10.0, 7.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let sum_txt = if en { &rep.summary_en } else { &rep.summary_th };
                            ui.label(RichText::new(format!("{sum_txt} ({})", rep.ran_at)).strong().color(sum_fg));
                        });

                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(330.0).show(ui, |ui| {
                        for chk in &rep.checks {
                            let (c_bg, c_fg, tag) = match chk.status {
                                DiagStatus::Ok => (
                                    tint_dark(Color32::from_rgb(16, 20, 30), accent, 0.15),
                                    accent,
                                    "OK",
                                ),
                                DiagStatus::Warn => (
                                    Color32::from_rgb(56, 42, 16),
                                    Color32::from_rgb(251, 191, 36),
                                    "WARN",
                                ),
                                DiagStatus::Fail => (
                                    Color32::from_rgb(65, 22, 24),
                                    Color32::from_rgb(248, 113, 113),
                                    "FAIL",
                                ),
                            };
                            egui::Frame::none()
                                .fill(Color32::from_rgb(20, 24, 34))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(42, 50, 66)))
                                .rounding(Rounding::same(7.0))
                                .inner_margin(Margin::same(8.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        badge(ui, tag, c_bg, c_fg);
                                        ui.label(
                                            RichText::new(if en { chk.title_en } else { chk.title_th })
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if chk.key == "admin" && chk.status != DiagStatus::Ok {
                                                if ui.small_button(tr(&self.cfg.language).run_admin).clicked() {
                                                    let _ = relaunch_as_admin();
                                                }
                                            } else if chk.key == "multi_instance" && chk.status == DiagStatus::Fail {
                                                if ui.small_button(if en { "Unlock" } else { "ปลดล็อก" }).clicked() {
                                                    self.confirm_unlock_multi = true;
                                                }
                                            }
                                        });
                                    });
                                    ui.label(
                                        RichText::new(if en { &chk.detail_en } else { &chk.detail_th })
                                            .size(11.5)
                                            .color(Color32::from_rgb(203, 213, 225)),
                                    );
                                    let hint = if en { &chk.fix_hint_en } else { &chk.fix_hint_th };
                                    if !hint.is_empty() {
                                        ui.label(RichText::new(format!("-> {hint}")).size(11.0).color(c_fg));
                                    }
                                });
                            ui.add_space(4.0);
                        }
                    });
                }
            });
        if !open {
            self.diag_modal_open = false;
        }
    }

    pub(super) fn render_safe_mode_modal(&mut self, ctx: &egui::Context, accent: Color32) {
        let Some(prompt) = self.safe_mode_prompt.clone() else {
            return;
        };
        let en = is_en(&self.cfg.language);
        let mut open = true;
        let mut action_choice: Option<Option<usize>> = None; // Some(Some(limit)) = capped, Some(None) = override all, None = wait

        egui::Window::new(if en {
            "Safe Mode Resource Check"
        } else {
            "Safe Mode: ตรวจสอบทรัพยากรเครื่องก่อนเปิดหลายบัญชี"
        })
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .default_width(480.0)
        .show(ctx, |ui| {
            let a = &prompt.assessment;
            egui::Frame::none()
                .fill(Color32::from_rgb(56, 42, 16))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(217, 119, 6)))
                .rounding(Rounding::same(8.0))
                .inner_margin(Margin::same(10.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let warnings = if en { &a.warnings_en } else { &a.warnings_th };
                    for w in warnings {
                        ui.label(RichText::new(format!("• {w}")).size(12.0).color(Color32::from_rgb(254, 243, 199)));
                    }
                });

            ui.add_space(8.0);
            let stats = if en {
                format!(
                    "Currently running: {} | Requested: {} | Safe Mode cap: {}\nAvailable RAM: {} MB / {} MB (est. ~{} MB/window) | CPU: {} threads",
                    a.currently_running,
                    a.requested_new,
                    a.max_concurrent,
                    a.avail_ram_mb,
                    a.total_ram_mb,
                    a.est_ram_per_account_mb,
                    a.cpu_cores
                )
            } else {
                format!(
                    "กำลังเปิดอยู่: {} จอ | กำลังจะเปิดเพิ่ม: {} จอ | ขีดจำกัด Safe Mode: {} จอ\nRAM ว่าง: {} MB / {} MB (ประเมิน ~{} MB/จอ) | CPU: {} threads",
                    a.currently_running,
                    a.requested_new,
                    a.max_concurrent,
                    a.avail_ram_mb,
                    a.total_ram_mb,
                    a.est_ram_per_account_mb,
                    a.cpu_cores
                )
            };
            ui.label(RichText::new(stats).size(11.5).color(Color32::from_rgb(190, 200, 216)));

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let cap_n = a.allowed_to_launch_now;
                let safe_btn_lbl = if en {
                    format!("Launch Safe Cap ({cap_n})")
                } else {
                    format!("เปิดเท่าที่เครื่องไหว ({cap_n} จอ)")
                };
                if ui
                    .add_enabled(
                        cap_n > 0,
                        egui::Button::new(RichText::new(safe_btn_lbl).strong().color(Color32::BLACK))
                            .fill(accent)
                            .rounding(Rounding::same(7.0)),
                    )
                    .clicked()
                {
                    action_choice = Some(Some(cap_n));
                }

                if ui
                    .button(if en {
                        "Override Once (Launch All)"
                    } else {
                        "ยืนยันเปิดทั้งหมด (ข้ามเตือนครั้งนี้)"
                    })
                    .clicked()
                {
                    action_choice = Some(None);
                }

                if ui.button(if en { "Cancel" } else { "ยกเลิก" }).clicked() {
                    self.safe_mode_prompt = None;
                }
            });
        });

        if !open {
            self.safe_mode_prompt = None;
        } else if let Some(cap_opt) = action_choice {
            self.safe_mode_prompt = None;
            self.execute_safe_mode_action(ctx, prompt.action, cap_opt);
        }
    }

    pub(super) fn execute_safe_mode_action(
        &mut self,
        ctx: &egui::Context,
        action: SafeModePendingAction,
        limit_opt: Option<usize>,
    ) {
        match action {
            SafeModePendingAction::LaunchSelected {
                mut ids,
                place_override,
                ps_override,
            } => {
                if let Some(lim) = limit_opt {
                    ids.truncate(lim);
                }
                if ids.is_empty() {
                    self.push_toast("No accounts within Safe Mode limit", true);
                    return;
                }
                let ctrl = Arc::clone(&self.ctrl);
                let tx = self.tx.clone();
                let c = ctx.clone();
                let count = ids.len();
                thread::spawn(move || {
                    let _ = ctrl.launch_selected(&ids, &place_override, &ps_override);
                    let _ = tx.send(BgEvent::Snapshot(ctrl.snapshot()));
                    let _ = tx.send(BgEvent::Toast(format!("Launched {count} account(s)"), false));
                    c.request_repaint();
                });
            }
            SafeModePendingAction::ResumeAll => {
                self.snapshot = self.ctrl.resume_all();
                self.push_toast("Resumed Auto-Rejoin for all active accounts", false);
            }
            SafeModePendingAction::RejoinAll => {
                let ctrl = Arc::clone(&self.ctrl);
                let tx = self.tx.clone();
                let c = ctx.clone();
                let limit = limit_opt;
                thread::spawn(move || {
                    let ids: Vec<String> = ctrl
                        .snapshot()
                        .accounts
                        .into_iter()
                        .filter(|a| a.enabled)
                        .map(|a| a.account_id)
                        .collect();
                    let target_ids = if let Some(lim) = limit {
                        ids.into_iter().take(lim).collect()
                    } else {
                        ids
                    };
                    let n = ctrl.rejoin_accounts(&target_ids);
                    let _ = tx.send(BgEvent::Snapshot(ctrl.snapshot()));
                    let _ = tx.send(BgEvent::Toast(format!("Rejoining {n} account(s)"), false));
                    c.request_repaint();
                });
            }
            SafeModePendingAction::RejoinSelected { mut ids } => {
                if let Some(lim) = limit_opt {
                    ids.truncate(lim);
                }
                let ctrl = Arc::clone(&self.ctrl);
                let tx = self.tx.clone();
                let c = ctx.clone();
                thread::spawn(move || {
                    let n = ctrl.rejoin_accounts(&ids);
                    let _ = tx.send(BgEvent::Snapshot(ctrl.snapshot()));
                    let _ = tx.send(BgEvent::Toast(format!("Rejoining {n} account(s)"), false));
                    c.request_repaint();
                });
            }
        }
    }

    pub(super) fn render_backup_modal(&mut self, ctx: &egui::Context, accent: Color32) {
        if !self.backup_modal_open {
            return;
        }
        let en = is_en(&self.cfg.language);
        let mut open = self.backup_modal_open;
        let title = if en {
            "Encrypted Backup / Restore & Import Safety"
        } else {
            "Backup / Restore แบบเข้ารหัส & ตรวจความปลอดภัย"
        };

        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(540.0)
            .show(ctx, |ui| {
                // Export section
                egui::Frame::none()
                    .fill(Color32::from_rgb(20, 24, 34))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(42, 50, 66)))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::same(10.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(if en { "Export Encrypted Backup (.rbxenc)" } else { "สำรองการตั้งค่าแบบเข้ารหัส (.rbxenc)" }).strong());
                        ui.horizontal(|ui| {
                            ui.radio_value(
                                &mut self.backup_use_dpapi,
                                false,
                                if en { "Password (PBKDF2 + ChaCha20 + HMAC)" } else { "รหัสผ่าน (ย้ายข้ามเครื่องได้)" },
                            );
                            ui.radio_value(
                                &mut self.backup_use_dpapi,
                                true,
                                if en { "Win32 DPAPI (Same PC Only)" } else { "Win32 DPAPI (เครื่องเดิมเท่านั้น)" },
                            );
                        });
                        if !self.backup_use_dpapi {
                            ui.horizontal(|ui| {
                                ui.label(if en { "Password:" } else { "รหัสผ่าน:" });
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.backup_password)
                                        .password(true)
                                        .hint_text(if en { "Min 4 chars" } else { "อย่างน้อย 4 ตัวอักษร" })
                                        .desired_width(220.0),
                                );
                            });
                        }
                        ui.checkbox(
                            &mut self.backup_include_cookies,
                            if en {
                                "Include encrypted cookies in backup (DPAPI/Password protected)"
                            } else {
                                "รวม Cookie บัญชีเข้าไปในไฟล์ Backup ด้วย (เข้ารหัสไว้ในไฟล์)"
                            },
                        );
                        if ui.add(primary_btn(if en { "Export Backup File" } else { "Export ไฟล์ Backup เข้ารหัส" })).clicked() {
                            let bundle = BackupBundle {
                                include_cookies: self.backup_include_cookies,
                                config: self.cfg.clone(),
                                workspaces: self.workspace_mgr.list(),
                                accounts_metadata: self.store.load(),
                                ..Default::default()
                            };
                            let enc_res = if self.backup_use_dpapi {
                                export_encrypted_backup_dpapi(&bundle)
                            } else {
                                export_encrypted_backup_password(&bundle, &self.backup_password)
                            };
                            match enc_res {
                                Ok(payload) => {
                                    if let Some(path) = rfd::FileDialog::new()
                                        .set_file_name("rainblox-backup.rbxenc")
                                        .add_filter("Rainblox Backup", &["rbxenc", "json"])
                                        .save_file()
                                    {
                                        match fs::write(&path, payload) {
                                            Ok(()) => self.push_toast("Exported encrypted backup", false),
                                            Err(e) => self.push_toast(e.to_string(), true),
                                        }
                                    }
                                }
                                Err(e) => self.push_toast(e, true),
                            }
                        }
                    });

                ui.add_space(8.0);

                // Import & Safety Scan section
                egui::Frame::none()
                    .fill(Color32::from_rgb(20, 24, 34))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(42, 50, 66)))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::same(10.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(if en { "Restore & Import Safety Scanner" } else { "นำเข้าไฟล์ & ตรวจความปลอดภัยก่อนกู้คืน" }).strong());
                        if !self.backup_use_dpapi {
                            ui.horizontal(|ui| {
                                ui.label(if en { "Decrypt Password:" } else { "รหัสผ่านถอดรหัส:" });
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.backup_password)
                                        .password(true)
                                        .desired_width(220.0),
                                );
                            });
                        }
                        if ui
                            .button(if en {
                                "Pick Backup (.rbxenc) or Config (.json) to Inspect"
                            } else {
                                "เลือกไฟล์ .rbxenc / .json เพื่อตรวจสอบก่อนนำเข้า"
                            })
                            .clicked()
                        {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("Backup / Config", &["rbxenc", "json"])
                                .pick_file()
                            {
                                match fs::read_to_string(&path) {
                                    Ok(raw) => {
                                        let fname = path
                                            .file_name()
                                            .map(|n| n.to_string_lossy().to_string())
                                            .unwrap_or_else(|| "import".to_string());
                                        if let Some(env) = inspect_backup_envelope(&raw) {
                                            let dec = if env.mode == "dpapi" {
                                                import_encrypted_backup_dpapi(&raw)
                                            } else {
                                                import_encrypted_backup_password(&raw, &self.backup_password)
                                            };
                                            match dec {
                                                Ok(bundle) => {
                                                    let report = validate_backup_bundle(&bundle);
                                                    self.pending_import_review = Some(PendingImportReview {
                                                        filename: fname,
                                                        payload: ImportPayload::FullBundle(bundle),
                                                        report,
                                                    });
                                                }
                                                Err(e) => self.push_toast(e, true),
                                            }
                                        } else {
                                            let mut report = validate_raw_import_file(&raw);
                                            if report.is_allowed() {
                                                match import_config_json(&raw) {
                                                    Ok(cfg) => {
                                                        report.merge(validate_config_safety(&cfg));
                                                        self.pending_import_review = Some(PendingImportReview {
                                                            filename: fname,
                                                            payload: ImportPayload::ConfigOnly(cfg),
                                                            report,
                                                        });
                                                    }
                                                    Err(e) => self.push_toast(e, true),
                                                }
                                            } else {
                                                self.pending_import_review = Some(PendingImportReview {
                                                    filename: fname,
                                                    payload: ImportPayload::ConfigOnly(self.cfg.clone()),
                                                    report,
                                                });
                                            }
                                        }
                                    }
                                    Err(e) => self.push_toast(e.to_string(), true),
                                }
                            }
                        }

                        if let Some(review) = self.pending_import_review.clone() {
                            ui.add_space(6.0);
                            let (lvl_bg, lvl_fg, lvl_txt) = match review.report.level {
                                SafetyLevel::Safe => (
                                    tint_dark(Color32::from_rgb(14, 17, 24), accent, 0.2),
                                    accent,
                                    if en { "SAFE TO IMPORT" } else { "ปลอดภัย พร้อมนำเข้า" },
                                ),
                                SafetyLevel::Warning => (
                                    Color32::from_rgb(56, 42, 16),
                                    Color32::from_rgb(251, 191, 36),
                                    if en { "WARNING — REVIEW BEFORE APPLY" } else { "มีคำเตือน — ตรวจสอบก่อนยืนยัน" },
                                ),
                                SafetyLevel::Blocked => (
                                    Color32::from_rgb(65, 22, 24),
                                    Color32::from_rgb(248, 113, 113),
                                    if en { "BLOCKED — UNSAFE FILE" } else { "ถูกบล็อก — ไฟล์ไม่ปลอดภัย" },
                                ),
                            };
                            egui::Frame::none()
                                .fill(lvl_bg)
                                .rounding(Rounding::same(6.0))
                                .inner_margin(Margin::same(8.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(RichText::new(format!("{}: {}", review.filename, lvl_txt)).strong().color(lvl_fg));
                                    match &review.payload {
                                        ImportPayload::ConfigOnly(c) => {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Config: {} ({}) • {} preset(s)",
                                                    c.game_name,
                                                    c.place_id,
                                                    c.game_presets.len()
                                                ))
                                                .size(11.5),
                                            );
                                        }
                                        ImportPayload::FullBundle(b) => {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Bundle v{} ({}) • {} workspace(s) • {} account(s) • cookies={}",
                                                    b.app_version,
                                                    b.created_at,
                                                    b.workspaces.len(),
                                                    b.accounts_metadata.len(),
                                                    b.include_cookies
                                                ))
                                                .size(11.5),
                                            );
                                        }
                                    }
                                    for f in &review.report.findings {
                                        let msg = if en { &f.message_en } else { &f.message_th };
                                        ui.label(RichText::new(format!("• [{}] {msg}", f.field)).size(11.0).color(Color32::from_rgb(226, 232, 240)));
                                    }
                                });

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        review.report.is_allowed(),
                                        primary_btn(if en { "Confirm Restore" } else { "ยืนยันกู้คืนข้อมูล" }),
                                    )
                                    .clicked()
                                {
                                    match review.payload {
                                        ImportPayload::ConfigOnly(cfg) => {
                                            self.persist_config(ctx, cfg);
                                            self.push_toast("Restored config safely", false);
                                        }
                                        ImportPayload::FullBundle(bundle) => {
                                            self.persist_config(ctx, bundle.config.clone());
                                            for ws in bundle.workspaces {
                                                let _ = self.workspace_mgr.save_raw_workspace(ws);
                                            }
                                            if !bundle.accounts_metadata.is_empty() {
                                                let mut existing = self.store.load();
                                                for imp_acc in bundle.accounts_metadata {
                                                    if let Some(cur) = existing
                                                        .iter_mut()
                                                        .find(|a| a.account_id == imp_acc.account_id)
                                                    {
                                                        let keep_cookie = cur.encrypted_cookie.clone();
                                                        *cur = imp_acc;
                                                        if !bundle.include_cookies || cur.encrypted_cookie.is_empty() {
                                                            cur.encrypted_cookie = keep_cookie;
                                                        }
                                                    } else if bundle.include_cookies && !imp_acc.encrypted_cookie.is_empty() {
                                                        existing.push(imp_acc);
                                                    }
                                                }
                                                let _ = self.store.save(&existing);
                                                self.snapshot = self.ctrl.reload_accounts_from_store();
                                            }
                                            self.reload_workspaces();
                                            self.sync_window_rect_drafts();
                                            self.push_toast("Restored encrypted backup safely", false);
                                        }
                                    }
                                    self.pending_import_review = None;
                                }
                                if ui.button(if en { "Discard" } else { "ยกเลิกไฟล์นี้" }).clicked() {
                                    self.pending_import_review = None;
                                }
                            });
                        }
                    });
            });

        if !open {
            self.backup_modal_open = false;
        }
    }

    pub(super) fn render_daily_report_section(&mut self, ui: &mut egui::Ui, accent: Color32) {
        let en = is_en(&self.cfg.language);
        if self.cached_daily_report.is_none() {
            self.refresh_daily_report_cache();
        }
        egui::Frame::none()
            .fill(Color32::from_rgb(20, 24, 34))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 53, 73)))
            .rounding(Rounding::same(8.0))
            .inner_margin(Margin::same(10.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(if en {
                    "Daily Disconnect & Health Report (CSV / JSON)"
                } else {
                    "รายงานประวัติรายวัน & ส่งออก CSV / JSON"
                }).strong());
                ui.horizontal_wrapped(|ui| {
                    let prev_date = self.selected_report_date.clone();
                    egui::ComboBox::from_id_salt("report_date_combo")
                        .selected_text(&self.selected_report_date)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for d in &self.report_dates {
                                ui.selectable_value(&mut self.selected_report_date, d.clone(), d);
                            }
                        });
                    if self.selected_report_date != prev_date {
                        self.refresh_daily_report_cache();
                    }
                    if ui.small_button(if en { "Refresh" } else { "อัปเดต" }).clicked() {
                        self.refresh_daily_report_cache();
                    }
                    if let Some(rep) = self.cached_daily_report.clone() {
                        if ui.small_button("Export CSV").clicked() {
                            let csv = export_daily_report_csv(&rep);
                            if let Some(path) = rfd::FileDialog::new()
                                .set_file_name(format!("rainblox-report-{}.csv", rep.date))
                                .add_filter("CSV", &["csv"])
                                .save_file()
                            {
                                match fs::write(&path, csv) {
                                    Ok(()) => self.push_toast("Exported daily CSV report", false),
                                    Err(e) => self.push_toast(e.to_string(), true),
                                }
                            }
                        }
                        if ui.small_button("Export JSON").clicked() {
                            if let Ok(json) = export_daily_report_json(&rep) {
                                if let Some(path) = rfd::FileDialog::new()
                                    .set_file_name(format!("rainblox-report-{}.json", rep.date))
                                    .add_filter("JSON", &["json"])
                                    .save_file()
                                {
                                    match fs::write(&path, json) {
                                        Ok(()) => self.push_toast("Exported daily JSON report", false),
                                        Err(e) => self.push_toast(e.to_string(), true),
                                    }
                                }
                            }
                        }
                    }
                });

                if let Some(ref rep) = self.cached_daily_report {
                    let sum = if en {
                        format!(
                            "Disconnects: {} | Rejoins: {} | Fatal: {} | Events: {}",
                            rep.total_disconnects, rep.total_rejoins, rep.total_fatal_errors, rep.total_events
                        )
                    } else {
                        format!(
                            "หลุดรวม: {} ครั้ง | รีจอยน์: {} ครั้ง | Fatal: {} | เหตุการณ์ทั้งหมด: {}",
                            rep.total_disconnects, rep.total_rejoins, rep.total_fatal_errors, rep.total_events
                        )
                    };
                    ui.label(RichText::new(sum).size(11.5).color(accent));
                    for row in rep.accounts.iter().take(5) {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{}: หลุด {}x | รีจอยน์ {}x | สำเร็จ {}% | Peak {}MB | HP {}",
                                    row.account_label,
                                    row.disconnect_count,
                                    row.rejoin_count,
                                    row.join_success_rate_pct,
                                    row.peak_ram_mb,
                                    row.health_score
                                ))
                                .size(11.0)
                                .color(Color32::from_rgb(203, 213, 225)),
                            );
                        });
                    }
                }
            });
    }

    pub(super) fn render_whats_new_modal(&mut self, ctx: &egui::Context, accent: Color32) {
        if !self.whats_new_open {
            return;
        }
        let en = is_en(&self.cfg.language);
        let mut open = self.whats_new_open;
        let mut mark_seen = false;

        egui::Window::new(format!("What's New in Rainblox v{APP_VERSION}"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(580.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(if en {
                        "Highlights in this update:"
                    } else {
                        "มีอะไรใหม่ในเวอร์ชันนี้:"
                    })
                    .strong()
                    .color(accent),
                );
                egui::ScrollArea::vertical().id_salt("whats_new_list").max_height(190.0).show(ui, |ui| {
                    for (title, desc) in whats_new_entries(&self.cfg.language) {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(format!("• {title}:")).strong().size(12.0).color(Color32::WHITE));
                            ui.label(RichText::new(desc).size(11.5).color(Color32::from_rgb(190, 200, 216)));
                        });
                    }
                });

                ui.separator();
                ui.label(RichText::new(if en {
                    "Send Feedback / Attach Auto-Redacted Diagnostics"
                } else {
                    "ส่ง Feedback หรือแนบข้อมูลตรวจระบบ (ปิดข้อมูลสำคัญอัตโนมัติ)"
                }).strong());
                ui.horizontal(|ui| {
                    ui.label(if en { "Category:" } else { "ประเภท:" });
                    egui::ComboBox::from_id_salt("fb_cat")
                        .selected_text(&self.feedback_category)
                        .show_ui(ui, |ui| {
                            for cat in ["Bug Report", "Feature Request", "Performance / RAM", "General"] {
                                ui.selectable_value(&mut self.feedback_category, cat.to_string(), cat);
                            }
                        });
                    ui.checkbox(
                        &mut self.feedback_attach_diag,
                        if en {
                            "Attach Redacted Diagnostics & Logs"
                        } else {
                            "แนบผล Diagnose & Log ล่าสุด (ซ่อน Cookie/Token/Webhook)"
                        },
                    );
                });
                ui.add(
                    egui::TextEdit::multiline(&mut self.feedback_note)
                        .hint_text(if en {
                            "Describe what happened or what you'd like improved..."
                        } else {
                            "พิมพ์ปัญหาที่พบหรือข้อเสนอแนะเพิ่มเติม..."
                        })
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );

                let bundle_preview = if self.feedback_attach_diag {
                    let logs = self.ctrl.logs();
                    build_redacted_feedback_bundle(
                        &self.feedback_category,
                        &self.feedback_note,
                        self.diag_report.as_ref(),
                        &logs,
                        &self.snapshot,
                    )
                } else {
                    crate::diagnostics::redact_sensitive_text(&self.feedback_note)
                };

                if self.feedback_attach_diag {
                    ui.label(
                        RichText::new(if en {
                            "Redacted Preview (cookies, tokens, webhook URLs, usernames scrubbed):"
                        } else {
                            "ตัวอย่างข้อมูลที่จะแนบ (ลบ Cookie, Ticket, Webhook URL และชื่อบัญชี/Windows ออกแล้ว):"
                        })
                        .size(11.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                    );
                    egui::ScrollArea::vertical().id_salt("fb_preview").max_height(110.0).show(ui, |ui| {
                        let mut preview_ro = bundle_preview.as_str();
                        ui.add(
                            egui::TextEdit::multiline(&mut preview_ro)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY),
                        );
                    });
                }

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.add(primary_btn(if en { "Copy Feedback Bundle" } else { "คัดลอก Feedback + Diagnostics" })).clicked() {
                        ctx.copy_text(bundle_preview.clone());
                        self.push_toast("Copied redacted feedback bundle", false);
                    }
                    if ui.button(if en { "Save Redacted .txt" } else { "บันทึกเป็นไฟล์ .txt" }).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_file_name(format!("rainblox-feedback-v{APP_VERSION}.txt"))
                            .add_filter("Text", &["txt"])
                            .save_file()
                        {
                            match fs::write(&path, &bundle_preview) {
                                Ok(()) => self.push_toast("Saved redacted feedback file", false),
                                Err(e) => self.push_toast(e.to_string(), true),
                            }
                        }
                    }
                    if ui.button("GitHub Issues").clicked() {
                        let _ = Command::new("cmd")
                            .args(["/c", "start", "", "https://github.com/Raririn01/Rainblox/issues/new"])
                            .spawn();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(if en { "Got it" } else { "รับทราบ / ปิด" }).clicked() {
                            mark_seen = true;
                        }
                    });
                });
            });

        if !open || mark_seen {
            self.whats_new_open = false;
            if self.cfg.last_seen_version != APP_VERSION {
                let mut next = self.cfg.clone();
                next.last_seen_version = APP_VERSION.to_string();
                self.persist_config(ctx, next);
            }
        }
    }

    pub(super) fn trigger_safe_mode_or_run(
        &mut self,
        ctx: &egui::Context,
        requested_new: usize,
        action: SafeModePendingAction,
    ) {
        let currently_running = self
            .snapshot
            .accounts
            .iter()
            .filter(|a| {
                a.pid.is_some()
                    || matches!(
                        a.status.as_str(),
                        "IN_GAME" | "LAUNCHING" | "JOINING" | "TELEPORTING"
                    )
            })
            .count();
        let assessment = crate::telemetry::evaluate_safe_mode_launch(
            &self.snapshot.system_resources,
            currently_running,
            requested_new,
            &self.cfg,
        );
        if assessment.should_warn {
            self.safe_mode_prompt = Some(super::SafeModePrompt { assessment, action });
        } else {
            self.execute_safe_mode_action(ctx, action, None);
        }
    }

    pub(super) fn sync_window_rect_drafts(&mut self) {
        self.window_rect_drafts.clear();
        for acc in &self.snapshot.accounts {
            self.window_rect_drafts
                .insert(acc.account_id.clone(), acc.window_rect.clone());
        }
        self.window_rect_dirty = false;
    }

    pub(super) fn apply_window_rect_drafts(&mut self) {
        let mut list = self.store.load();
        for acc in &mut list {
            if let Some(rect_opt) = self.window_rect_drafts.get(&acc.account_id) {
                acc.window_rect = rect_opt.clone();
            }
        }
        if let Err(e) = self.store.save(&list) {
            self.push_toast(e, true);
            return;
        }
        self.snapshot = self.ctrl.reload_accounts_from_store();
        self.window_rect_dirty = false;
        self.push_toast("Applied per-account window rectangles", false);
    }

    pub(super) fn render_account_window_layout_editor(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        accent: Color32,
    ) {
        let en = is_en(&self.cfg.language);
        if self.window_rect_drafts.is_empty() && !self.snapshot.accounts.is_empty() {
            self.sync_window_rect_drafts();
        }
        if self.snapshot.accounts.is_empty() {
            return;
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if en {
                    "Per-Account Position / Size & Preview"
                } else {
                    "ตำแหน่ง/ขนาดหน้าต่างรายบัญชี & ภาพตัวอย่างก่อน Apply"
                })
                .size(12.0)
                .strong()
                .color(Color32::from_rgb(203, 213, 225)),
            );
            if self.window_rect_dirty {
                badge(
                    ui,
                    if en { "PREVIEW DRAFT" } else { "พรีวิว (ยังไม่ Apply)" },
                    Color32::from_rgb(56, 42, 16),
                    Color32::from_rgb(251, 191, 36),
                );
            }
        });

        let mon_idx = self
            .cfg_draft
            .window_monitor
            .min(self.monitors.len().saturating_sub(1));
        let (mon_w, mon_h) = self
            .monitors
            .get(mon_idx)
            .map(|m| (m.width, m.height))
            .unwrap_or((1920, 1080));

        let mut changed_slot: Option<(String, Option<usize>)> = None;
        let mut capture_id: Option<String> = None;

        for acc in &self.snapshot.accounts {
            let draft_entry = self
                .window_rect_drafts
                .entry(acc.account_id.clone())
                .or_insert_with(|| acc.window_rect.clone());
            let mut is_custom = draft_entry.is_some();

            egui::Frame::none()
                .fill(Color32::from_rgb(18, 22, 32))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 46, 64)))
                .rounding(Rounding::same(6.0))
                .inner_margin(Margin::symmetric(8.0, 6.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&acc.label).size(12.0).strong().color(Color32::WHITE));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .selectable_label(is_custom, if en { "Custom X/Y/W/H" } else { "กำหนด X/Y/W/H" })
                                .clicked()
                            {
                                is_custom = !is_custom;
                                if is_custom {
                                    *draft_entry = Some(AccountWindowRect {
                                        monitor: mon_idx,
                                        x: 0,
                                        y: 0,
                                        width: (mon_w / 2).clamp(320, 3840),
                                        height: (mon_h / 2).clamp(240, 2160),
                                    });
                                } else {
                                    *draft_entry = None;
                                }
                                self.window_rect_dirty = true;
                            }

                            if !is_custom {
                                let mut cur_slot = acc.window_slot;
                                let lbl = cur_slot
                                    .map(|s| format!("Zone #{s}"))
                                    .unwrap_or_else(|| "Auto".to_string());
                                egui::ComboBox::from_id_salt(("zone_pick", &acc.account_id))
                                    .selected_text(lbl)
                                    .width(92.0)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut cur_slot, None, "Auto");
                                        for z in 1..=6usize {
                                            ui.selectable_value(&mut cur_slot, Some(z), format!("Zone #{z}"));
                                        }
                                    });
                                if cur_slot != acc.window_slot {
                                    changed_slot = Some((acc.account_id.clone(), cur_slot));
                                }
                            }
                        });
                    });

                    if let Some(ref mut r) = draft_entry {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Mon:");
                            let m_lbl = self
                                .monitors
                                .get(r.monitor)
                                .map(|m| m.label.clone())
                                .unwrap_or_else(|| format!("#{}", r.monitor + 1));
                            egui::ComboBox::from_id_salt(("rect_mon", &acc.account_id))
                                .selected_text(m_lbl)
                                .width(115.0)
                                .show_ui(ui, |ui| {
                                    for m in &self.monitors {
                                        if ui.selectable_value(&mut r.monitor, m.index, &m.label).changed() {
                                            self.window_rect_dirty = true;
                                        }
                                    }
                                });
                            ui.label("X:");
                            if ui.add(egui::DragValue::new(&mut r.x).range(0..=mon_w)).changed() {
                                self.window_rect_dirty = true;
                            }
                            ui.label("Y:");
                            if ui.add(egui::DragValue::new(&mut r.y).range(0..=mon_h)).changed() {
                                self.window_rect_dirty = true;
                            }
                            ui.label("W:");
                            if ui.add(egui::DragValue::new(&mut r.width).range(320..=mon_w)).changed() {
                                self.window_rect_dirty = true;
                            }
                            ui.label("H:");
                            if ui.add(egui::DragValue::new(&mut r.height).range(240..=mon_h)).changed() {
                                self.window_rect_dirty = true;
                            }
                            if acc.pid.is_some()
                                && ui
                                    .small_button(if en { "Capture" } else { "จับจากจอจริง" })
                                    .clicked()
                            {
                                capture_id = Some(acc.account_id.clone());
                            }
                        });
                    }
                });
            ui.add_space(4.0);
        }

        if let Some((aid, new_slot)) = changed_slot {
            let mut list = self.store.load();
            if let Some(a) = list.iter_mut().find(|a| a.account_id == aid) {
                a.window_slot = new_slot;
            }
            let _ = self.store.save(&list);
            self.snapshot = self.ctrl.reload_accounts_from_store();
        }

        if let Some(aid) = capture_id {
            match self.ctrl.capture_account_window_rect(&aid) {
                Ok(rect) => {
                    self.window_rect_drafts.insert(aid, Some(rect));
                    self.window_rect_dirty = true;
                    self.push_toast("Captured current Roblox window bounds into preview", false);
                }
                Err(e) => self.push_toast(e, true),
            }
        }

        ui.horizontal_wrapped(|ui| {
            if ui
                .add(primary_btn(if en {
                    "Apply & Arrange Windows"
                } else {
                    "Apply & จัดเรียงหน้าต่างจริง"
                }))
                .clicked()
            {
                self.apply_window_rect_drafts();
                self.persist_config(ctx, self.cfg_draft.clone());
                let ctrl = Arc::clone(&self.ctrl);
                let tx = self.tx.clone();
                let c = ctx.clone();
                thread::spawn(move || {
                    let n = ctrl.tile_windows_now();
                    let _ = tx.send(BgEvent::Toast(format!("Arranged {n} Roblox windows"), false));
                    c.request_repaint();
                });
            }
            if self.window_rect_dirty
                && ui
                    .button(if en { "Reset Draft" } else { "ยกเลิก Draft" })
                    .clicked()
            {
                self.sync_window_rect_drafts();
            }
        });
        let _ = accent;
    }
}
