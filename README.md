# Rainblox — Roblox Multi-Account & Auto-Rejoin Watchdog

Windows desktop app for running multiple Roblox PC accounts simultaneously with per-instance crash/disconnect monitoring and automatic rejoin.

## Features

- **2-Column Drag & Drop Board (`ปิดทำงาน` | `ทำงาน`)**: Drag account cards (or click quick-move buttons) to start/stop accounts cleanly. Closing an account disables Auto-Rejoin for it so it stays closed.
- **Multi-Instance Unlock**: Holds `ROBLOX_singletonEvent` so multiple `RobloxPlayerBeta.exe` windows can run side by side.
- **Quick Login & Encrypted Storage**: Add accounts with a 6-character Roblox Quick Login code or `.ROBLOSECURITY` cookie. Cookies are encrypted locally using **Windows DPAPI** (`accounts.json`, ignored by Git).
- **Isolated Per-PID Watchdog**: Matches each account to its own PID and Roblox Player log (`websiteBTId` and `Engine => Native` `rbxuid`), relaunching only the disconnected/crashed window without touching healthy ones.
- **Window Tiling & Target Override**: Tile visible Roblox windows in a balanced grid and launch selected accounts into a custom Place ID, URL, or Private Server.

## Quick Start

1. Double-click `Start_AutoRejoin.bat` (or `Start_AutoRejoin_Admin.bat` if Roblox runs as Administrator).
2. Click **`+ เพิ่มบัญชี`** and sign in with **Quick Login (6-digit code)** or paste a cookie.
3. Drag accounts you want active to **`ทำงาน`** and enable **`Auto-Rejoin`**.

## CLI Modes

- `python app.py` — Launch desktop app (Microsoft Edge `--app` window)
- `python app.py --tk` — Launch legacy Tkinter GUI
- `python app.py --headless` — Run console watchdog without GUI
- `python app.py --check-once` — Print read-only JSON status snapshot

## Tests

```powershell
python -m unittest test_watchdog.py -v
python test_ui_e2e.py
```
