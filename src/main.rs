#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::Vec2;

use rainblox::accounts::AccountStore;
use rainblox::config::load_config;
use rainblox::roblox_api::RobloxAuthClient;
use rainblox::ui::RainbloxApp;
use rainblox::watchdog::WatchdogController;
use rainblox::win32::{
    attach_parent_console_if_cli, bring_existing_rainblox_to_front, AppSingleInstanceGuard,
    MultiInstanceGuard,
};

fn parse_arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find_map(|w| {
        if w[0] == flag {
            Some(w[1].clone())
        } else {
            None
        }
    })
}

fn resolve_base_dir() -> PathBuf {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let cwd = env::current_dir().ok();

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(ref d) = exe_dir {
        let mut cur = d.clone();
        for _ in 0..=4 {
            if !candidates.contains(&cur) {
                candidates.push(cur.clone());
            }
            if !cur.pop() {
                break;
            }
        }
    }
    if let Some(ref d) = cwd {
        if !candidates.contains(d) {
            candidates.push(d.clone());
        }
    }

    if let Some(dir) = candidates.iter().find(|d| d.join("accounts.json").exists()) {
        return dir.clone();
    }
    if let Some(dir) = candidates
        .iter()
        .find(|d| d.join("Cargo.toml").exists() && d.join("config.json").exists())
    {
        return dir.clone();
    }
    if let Some(dir) = exe_dir.as_ref().filter(|d| d.join("config.json").exists()) {
        return dir.clone();
    }
    if let Some(dir) = cwd.as_ref().filter(|d| d.join("config.json").exists()) {
        return dir.clone();
    }

    exe_dir
        .or(cwd)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn main() {
    attach_parent_console_if_cli();
    let args: Vec<String> = env::args().collect();

    let base_dir = resolve_base_dir();

    let config_path = parse_arg_value(&args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| base_dir.join("config.json"));
    let accounts_path = parse_arg_value(&args, "--accounts")
        .map(PathBuf::from)
        .unwrap_or_else(|| base_dir.join("accounts.json"));

    let check_once = args.iter().any(|a| a == "--check-once");
    let autostart_flag = args.iter().any(|a| a == "--autostart");

    let _app_instance_guard = if !check_once {
        match AppSingleInstanceGuard::acquire() {
            Ok(guard) => Some(guard),
            Err(()) => {
                let _ = bring_existing_rainblox_to_front();
                return;
            }
        }
    } else {
        None
    };

    let cfg = load_config(&config_path);
    let store = AccountStore::new(&accounts_path);
    let auth = RobloxAuthClient::new();
    let multi_guard = Arc::new(MultiInstanceGuard::new(None));

    if !check_once && cfg.enable_multi_instance {
        let _ = multi_guard.acquire();
    } else if check_once && cfg.enable_multi_instance {
        let _ = multi_guard.acquire();
    }

    let ctrl = Arc::new(WatchdogController::new(
        cfg.clone(),
        store.clone(),
        auth.clone(),
        Arc::clone(&multi_guard),
        Some(base_dir.join("logs")),
    ));

    if check_once {
        let snap = ctrl.snapshot();
        multi_guard.release();
        match serde_json::to_string_pretty(&snap) {
            Ok(json_out) => println!("{json_out}"),
            Err(e) => {
                eprintln!("Failed to serialize snapshot: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if cfg.auto_start_watchdog || autostart_flag {
        ctrl.start();
    }

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Rainblox — Multi-Account & Auto-Rejoin")
            .with_icon(Arc::new(build_app_icon()))
            .with_inner_size(Vec2::new(1120.0, 740.0))
            .with_min_inner_size(Vec2::new(820.0, 560.0)),
        ..Default::default()
    };

    let ctrl_close = Arc::clone(&ctrl);
    let guard_close = Arc::clone(&multi_guard);
    let res = eframe::run_native(
        "Rainblox",
        options,
        Box::new(move |cc| {
            Ok(Box::new(RainbloxApp::new(
                cc,
                ctrl,
                store,
                auth,
                multi_guard,
                config_path,
                cfg,
            )))
        }),
    );

    ctrl_close.stop();
    guard_close.release();
    if let Err(e) = res {
        eprintln!("Rainblox UI error: {e}");
        std::process::exit(1);
    }
}

fn build_app_icon() -> eframe::egui::IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    let center = (size as f32 - 1.0) * 0.5;
    let angle = -0.26_f32; // slight ~15 deg Roblox-style tilt
    let (sin_a, cos_a) = angle.sin_cos();

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 - center;
            let fy = y as f32 - center;
            // Rounded square badge bounds
            let ax = fx.abs() - 10.0;
            let ay = fy.abs() - 10.0;
            let out_dist = ax.max(0.0).hypot(ay.max(0.0)) + ax.max(ay).min(0.0) - 5.5;
            if out_dist > 0.7 {
                continue;
            }
            let alpha = ((0.7 - out_dist).clamp(0.0, 1.0) * 255.0) as u8;

            // Default dark slate + emerald border
            let mut r = 13u8;
            let mut g = 24u8;
            let mut b = 22u8;
            if out_dist > -1.3 {
                r = 34;
                g = 197;
                b = 94;
            } else {
                // Tilted outer & inner square ring in center
                let rx = (fx * cos_a - fy * sin_a).abs();
                let ry = (fx * sin_a + fy * cos_a).abs();
                let d_outer = rx.max(ry);
                if d_outer <= 7.8 && d_outer >= 2.8 {
                    r = 245;
                    g = 250;
                    b = 248;
                } else if d_outer < 2.8 {
                    r = 34;
                    g = 197;
                    b = 94;
                }
            }

            let idx = (y * size + x) * 4;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = alpha;
        }
    }

    eframe::egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}
