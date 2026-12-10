# Rainblox — Pure-Rust Roblox Multi-Account & Auto-Rejoin Watchdog

Native Windows desktop application written in pure **Rust** (`eframe` / `egui` + Win32 API) for running multiple Roblox PC accounts simultaneously with isolated cookies, low memory overhead, and automatic per-window recovery.

## ติดตั้งง่าย (Easy Install — Windows 10/11)

### วิธีที่ 1: ดาวน์โหลดแล้วเปิดได้เลย (แนะนำ — ไม่ต้องติดตั้งอะไรเพิ่ม)
1. ไปที่หน้า **[Releases (เวอร์ชันล่าสุด)](https://github.com/Raririn01/Rainblox/releases/latest)**
2. ดาวน์โหลด **`rainblox.exe`** (ไฟล์เดียวจบ ~6.5 MB) หรือ **`Rainblox-windows-x64.zip`**
3. ดับเบิลคลิกเปิดใช้งานทันที (ไม่ต้องลง Python หรือ WebView2)

### วิธีที่ 2: ติดตั้งอัตโนมัติใน 1 บรรทัด (PowerShell)
วางคำสั่งนี้ใน PowerShell เพื่อดาวน์โหลดลง `%LOCALAPPDATA%\Rainblox` พร้อมสร้างไอคอนบนหน้าจอ Desktop และ Start Menu ให้อัตโนมัติ (อัปเดตทับได้โดยไม่ลบ `config.json` / `accounts.json` เดิม):

```powershell
irm https://raw.githubusercontent.com/Raririn01/Rainblox/main/install.ps1 | iex
```

---

## Features

- **Pure-Rust Native UI (`egui` / `eframe`)**: Compiles into a single standalone `.exe` (~6.5 MB, Obsidian Minimal theme) with no Python runtime or browser WebView required.
- **2-Column Drag & Drop Split Board (`ปิดทำงาน` | `ทำงาน`)**: Drag account cards natively across lanes or click quick-move buttons. Stopping an account disables Auto-Rejoin for it so it stays closed.
- **Per-Account Games & Auto-Rejoin Policies**: Independent Game Presets Library + Roblox API lookup, per-account `join_mode` (`auto` / `public` / `private` / `job` + `job_id`), timing overrides, `max_retries` auto-pause, `periodic_restart_min`, and `group_tag` filtering.
- **Anti-Conflict & Error Protection**:
  - **Global Closest-Pair PID↔Log Binding + Duplicate Sweeper**: Prevents idle/closed logs from stealing another account's PID and automatically closes orphaned duplicate windows for the same `user_id` to break Error 273/276 ping-pong loops.
  - **Shared Cookie Isolation**: Automatically clears `%LOCALAPPDATA%\Roblox\LocalStorage\RobloxCookies.dat` (with retry) before `roblox-player:` launches and upon multi-account `IN_GAME`.
  - **Smart Roblox Error Recovery**: Fast recovery on `264/273/276` (another device) and `278` (AFK 20m); stays `TELEPORTING` on `285`; breaks out cleanly on `769–773` (`TeleportFailed`); smart backoff on `268`, `275`, `524/525/533`, `529`, and `HTTP 429`; auto-pauses with Discord alerts on fatal errors (`280` outdated client / `600`/`610` restricted).
  - **Minimized Taskbar Window Support**: Uses `IsIconic` + `GetWindowPlacement` so minimized Roblox windows are never misdetected as `TRAY_ONLY`.
- **Setup Wizard, Themes & Multi-Monitor Tiling**: 3-step Setup Wizard, Thai/English i18n, 3 view densities (`card` / `compact` / `list`), 5 accent themes, multi-monitor `grid` or `custom_size` window tiling, Discord Webhook alerts, and Config Export/Import (excludes cookies).
- **Windows DPAPI Encrypted Cookie Storage**: Uses native `CryptProtectData` / `CryptUnprotectData` (`accounts.json`, ignored by Git).

## Build from Source (สำหรับนักพัฒนา)

```powershell
# Run unit & integration tests
cargo test --offline

# Build release executable
cargo build --release --offline

# Print read-only JSON status snapshot
.\target\release\rainblox.exe --check-once
```

Double-click `Start_AutoRejoin.bat` (or `Start_AutoRejoin_Admin.bat` if Roblox runs as Administrator) to launch the app.
