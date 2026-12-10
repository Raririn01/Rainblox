# Rainblox — Pure-Rust Roblox Multi-Account & Auto-Rejoin Watchdog

Native Windows desktop application written in pure **Rust** (`eframe` / `egui` + Win32 API) for running multiple Roblox PC accounts simultaneously with isolated cookies, low memory overhead, and automatic per-window recovery.

## Features

- **Pure-Rust Native UI (`egui` / `eframe`)**: Compiles into a single standalone `.exe` (~6.4 MB) with no Python runtime or browser WebView required.
- **2-Column Drag & Drop Split Board (`ปิดทำงาน` | `ทำงาน`)**: Drag account cards natively across lanes or click quick-move buttons. Stopping an account disables Auto-Rejoin for it so it stays closed.
- **Per-Account Games & Auto-Rejoin Policies**: Independent Game Presets Library + Roblox API lookup, per-account `join_mode` (`auto` / `public` / `private` / `job` + `job_id`), timing overrides, `max_retries` auto-pause, `periodic_restart_min`, and `group_tag` filtering.
- **Shared Cookie Isolation & Error 273/276 Fast-Recovery**: Automatically clears `%LOCALAPPDATA%\Roblox\LocalStorage\RobloxCookies.dat` before `roblox-player:` launches and upon multi-account `IN_GAME` to prevent cross-account bleed, plus 3-second fast relaunch on `273`/`276` ("another device") conflicts.
- **Setup Wizard, Themes & Multi-Monitor Tiling**: 3-step Setup Wizard, Thai/English i18n, 3 view densities (`card` / `compact` / `list`), 5 accent themes, multi-monitor `grid` or `custom_size` window tiling, Discord Webhook alerts, and Config Export/Import (excludes cookies).
- **Windows DPAPI Encrypted Cookie Storage**: Uses native `CryptProtectData` / `CryptUnprotectData` (`accounts.json`, ignored by Git).

## Build & Run

```powershell
# Run unit & integration tests
cargo test --offline

# Build release executable
cargo build --release --offline

# Print read-only JSON status snapshot
.\target\release\rainblox.exe --check-once
```

Double-click `Start_AutoRejoin.bat` (or `Start_AutoRejoin_Admin.bat` if Roblox runs as Administrator) to launch the app.
