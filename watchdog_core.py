"""Core watchdog, log parser, and Roblox URI launcher for Anime Adventures."""
from __future__ import annotations

import csv
import ctypes
import io
import json
import os
import re
import socket
import subprocess
import threading
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable
from urllib.parse import parse_qs, urlparse

from multi_account import (
    AccountProfile,
    MultiInstanceGuard,
    RobloxAuthClient,
    RobloxAuthError,
    RobloxTransientError,
    arrange_roblox_windows,
    build_player_protocol_uri,
    extract_private_server_code,
    redact_launch_uri,
    send_discord_webhook,
)

try:
    import winreg
except ImportError:
    winreg = None  # type: ignore[assignment]

DEFAULT_PLACE_ID = "8304191830"
DEFAULT_UNIVERSE_ID = "3183403065"
DEFAULT_GAME_NAME = "Anime Adventures"

DEFAULT_GAME_PRESETS: list[dict[str, str]] = [
    {
        "preset_id": "preset_aa",
        "name": DEFAULT_GAME_NAME,
        "place_id": DEFAULT_PLACE_ID,
        "universe_id": DEFAULT_UNIVERSE_ID,
        "icon_url": "",
        "private_server_url": "",
    }
]

DEFAULT_CONFIG: dict = {
    "game_name": DEFAULT_GAME_NAME,
    "place_id": DEFAULT_PLACE_ID,
    "universe_id": DEFAULT_UNIVERSE_ID,
    "private_server_url": "",
    "check_interval_sec": 3,
    "disconnect_grace_sec": 12,
    "teleport_grace_sec": 25,
    "tray_grace_sec": 6,
    "join_timeout_sec": 70,
    "relaunch_cooldown_sec": 45,
    "require_internet": True,
    "auto_start_watchdog": False,
    "launch_stagger_sec": 8,
    "enable_multi_instance": True,
    "auto_tile_windows": False,
    "setup_completed": False,
    "language": "th",
    "view_density": "card",
    "accent_theme": "emerald",
    "window_layout_mode": "grid",
    "window_width": 800,
    "window_height": 600,
    "window_monitor": 0,
    "discord_webhook_url": "",
    "game_presets": list(DEFAULT_GAME_PRESETS),
}

_CREATE_NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)

_RE_JOINING = re.compile(r"! Joining game '[^']+' place (\d+)")
_RE_LOADTIME = re.compile(r"Report game_join_loadtime:\s*placeid:(\d+).*?universeid:(\d+)")
_RE_CONN_ACCEPTED = re.compile(r"\[DFLog::NetworkClient\]\s*Connection accepted from")
_RE_DO_TELEPORT = re.compile(r"UgcExperienceController:\s*doTeleport")
_RE_SEND_DISCONNECT = re.compile(r"Sending disconnect with reason:\s*(\d+)")
_RE_DISCONNECT_REASON_RX = re.compile(
    r"(?:Disconnect reason received|Disconnection Notification\. Reason):\s*(\d+)"
)
_RE_SAME_ACCOUNT = re.compile(
    r"same account launched|joined a? ?game from another device|\breason:\s*(?:273|276)\b",
    re.IGNORECASE,
)
_RE_LOST_REASON = re.compile(r"Lost connection with reason\s*:")
_RE_CONN_LOST = re.compile(r"\[FLog::Network\]\s*Connection lost|\[DFLog::NetworkClient\]\s*Client:Disconnect")
_RE_HOME_APP = re.compile(
    r"returnToLuaApp|UgcExperienceController:\s*finalized|leaveUGCGameInternal|destroyLuaApp:\s*\(stage:UGCGame\)"
)
_RE_ERROR_PROMPT = re.compile(
    r"ErrorPrompt|Disconnected from|\bErrorCode\D+(26\d|27\d|28\d|29\d|52\d)\b"
)
_RE_LOG_FILENAME_TS = re.compile(r"_(\d{8}T\d{6})Z_Player_")
_RE_WEBSITE_BTID = re.compile(r"(?:websiteBTId is|BTID is overriden to)\s+(\d+)")
_RE_ENGINE_RBXUID = re.compile(r"Engine => Native set RBXEventTrackerV2 as [^\r\n]*\brbxuid=(\d+)")


def default_log_dir() -> Path:
    local_app = os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
    return Path(local_app) / "Roblox" / "logs"


def clear_roblox_shared_cookies(local_app_data: str | Path | None = None) -> bool:
    """Remove Roblox's shared LocalStorage/RobloxCookies.dat to prevent cross-account bleed."""
    base = Path(local_app_data) if local_app_data is not None else Path(
        os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
    )
    cookie_file = base / "Roblox" / "LocalStorage" / "RobloxCookies.dat"
    try:
        if cookie_file.is_file():
            cookie_file.unlink()
            return True
    except OSError:
        return False
    return False


def normalize_game_presets(raw: object) -> list[dict[str, str]]:
    """Normalize game_presets list from config JSON into clean preset dicts."""
    if not isinstance(raw, list):
        return [dict(item) for item in DEFAULT_GAME_PRESETS]
    cleaned: list[dict[str, str]] = []
    seen_ids: set[str] = set()
    for idx, row in enumerate(raw):
        if not isinstance(row, dict):
            continue
        pid = str(row.get("place_id") or "").strip()
        if not pid.isdigit():
            continue
        preset_id = str(row.get("preset_id") or f"preset_{pid}_{idx}").strip()
        if preset_id in seen_ids:
            preset_id = f"{preset_id}_{idx}"
        seen_ids.add(preset_id)
        cleaned.append(
            {
                "preset_id": preset_id,
                "name": str(row.get("name") or f"Place {pid}").strip(),
                "place_id": pid,
                "universe_id": str(row.get("universe_id") or "").strip(),
                "icon_url": str(row.get("icon_url") or "").strip(),
                "private_server_url": str(row.get("private_server_url") or "").strip(),
            }
        )
    if not cleaned:
        return [dict(item) for item in DEFAULT_GAME_PRESETS]
    return cleaned


def load_config(path: str | Path) -> dict:
    """Load config JSON safely and backfill any missing default keys."""
    cfg = dict(DEFAULT_CONFIG)
    cfg["game_presets"] = [dict(item) for item in DEFAULT_GAME_PRESETS]
    p = Path(path)
    if p.exists():
        try:
            loaded = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                for key, default_val in DEFAULT_CONFIG.items():
                    if key in loaded and loaded[key] is not None:
                        cfg[key] = loaded[key]
        except (OSError, json.JSONDecodeError):
            pass
    cfg["place_id"] = str(cfg.get("place_id") or DEFAULT_PLACE_ID).strip()
    cfg["universe_id"] = str(cfg.get("universe_id") or DEFAULT_UNIVERSE_ID).strip()
    cfg["private_server_url"] = str(cfg.get("private_server_url") or "").strip()
    cfg["game_presets"] = normalize_game_presets(cfg.get("game_presets"))
    if cfg.get("language") not in ("th", "en"):
        cfg["language"] = "th"
    if cfg.get("view_density") not in ("card", "compact", "list"):
        cfg["view_density"] = "card"
    if cfg.get("accent_theme") not in ("emerald", "violet", "sky", "amber", "mono"):
        cfg["accent_theme"] = "emerald"
    if cfg.get("window_layout_mode") not in ("grid", "custom_size"):
        cfg["window_layout_mode"] = "grid"
    return cfg


def save_config(path: str | Path, cfg: dict) -> dict:
    """Persist normalized configuration to disk."""
    merged = dict(DEFAULT_CONFIG)
    for key in DEFAULT_CONFIG:
        if key in cfg and cfg[key] is not None:
            merged[key] = cfg[key]
    merged["place_id"] = str(merged["place_id"]).strip() or DEFAULT_PLACE_ID
    merged["universe_id"] = str(merged["universe_id"]).strip() or DEFAULT_UNIVERSE_ID
    merged["private_server_url"] = str(merged["private_server_url"]).strip()
    merged["game_presets"] = normalize_game_presets(merged.get("game_presets"))
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps(merged, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return merged


def build_launch_uri(place_id: str, private_server_url: str = "") -> str:
    """Build a valid Windows `roblox://` URI for public or private server launch."""
    pid = str(place_id or "").strip()
    if not pid.isdigit():
        raise ValueError(f"Invalid place_id {place_id!r}: must contain digits only")

    ps_raw = (private_server_url or "").strip()
    if not ps_raw:
        return f"roblox://experiences/start?placeId={pid}"

    if "/share" in ps_raw.lower() and "code=" in ps_raw.lower():
        candidate = ps_raw if "://" in ps_raw else f"https://{ps_raw}"
        parsed = urlparse(candidate)
        qs = parse_qs(parsed.query)
        code = (qs.get("code") or [""])[0].strip()
        share_type = (qs.get("type") or ["Server"])[0].strip() or "Server"
        if code:
            return f"roblox://navigation/share_links?code={code}&type={share_type}"

    code = extract_private_server_code(ps_raw)
    if not code:
        raise ValueError(f"Invalid private_server_url {private_server_url!r}: no link code found")
    return f"roblox://experiences/start?placeId={pid}&linkCode={code}"


@dataclass
class LogState:
    state: str = "UNKNOWN"  # UNKNOWN | JOINING | IN_GAME | TELEPORTING | DISCONNECTED | HOME_APP
    place_id: str = ""
    universe_id: str = ""
    last_event_text: str = "Initialized"
    state_since: float = 0.0
    ever_connected: bool = False
    last_reason: str = ""
    same_account_conflict: bool = False


class LogStateParser:
    """Incremental parser tracking Roblox client state transitions from Player logs."""

    def __init__(self, now: float | None = None) -> None:
        ts = time.monotonic() if now is None else now
        self.info = LogState(state_since=ts)
        self._current_path: Path | None = None
        self._offset: int = 0
        self._remainder: str = ""

    def reset(self, now: float | None = None, initial_state: str = "UNKNOWN") -> None:
        ts = time.monotonic() if now is None else now
        self.info = LogState(state=initial_state, state_since=ts)
        self._current_path = None
        self._offset = 0
        self._remainder = ""

    def _set_state(self, new_state: str, now: float, event: str, reason: str = "", preserve_since_if_same: bool = False) -> None:
        if not (preserve_since_if_same and self.info.state == new_state):
            self.info.state_since = now
        self.info.state = new_state
        self.info.last_event_text = event
        if reason or new_state == "IN_GAME":
            self.info.last_reason = reason
        if new_state == "IN_GAME":
            self.info.same_account_conflict = False

    def feed_line(self, line: str, now: float | None = None) -> LogState:
        ts = time.monotonic() if now is None else now
        text = line.strip()
        if not text:
            return self.info

        m_join = _RE_JOINING.search(text)
        if m_join:
            self.info.place_id = m_join.group(1)
            self._set_state("JOINING", ts, f"Joining place {self.info.place_id}", preserve_since_if_same=False)
            return self.info

        m_load = _RE_LOADTIME.search(text)
        if m_load:
            self.info.place_id = m_load.group(1)
            self.info.universe_id = m_load.group(2)
            return self.info

        if _RE_CONN_ACCEPTED.search(text):
            self.info.ever_connected = True
            self._set_state("IN_GAME", ts, f"Connected (place {self.info.place_id or '?'})", reason="")
            return self.info

        if _RE_DO_TELEPORT.search(text):
            self._set_state("TELEPORTING", ts, "Teleport initiated", preserve_since_if_same=True)
            return self.info

        if _RE_SAME_ACCOUNT.search(text):
            self.info.same_account_conflict = True
            self._set_state(
                "DISCONNECTED",
                ts,
                "Same account conflict (273/276)",
                reason="Same account conflict (273/276)",
                preserve_since_if_same=True,
            )
            return self.info

        m_disc = _RE_SEND_DISCONNECT.search(text) or _RE_DISCONNECT_REASON_RX.search(text)
        if m_disc:
            code = m_disc.group(1)
            if code in ("273", "276"):
                self.info.same_account_conflict = True
                self._set_state(
                    "DISCONNECTED",
                    ts,
                    f"Same account conflict (reason {code})",
                    reason=f"reason {code}",
                    preserve_since_if_same=True,
                )
            elif code == "285" or self.info.state == "TELEPORTING":
                self._set_state("TELEPORTING", ts, f"Teleport transfer (reason {code})", preserve_since_if_same=True)
            else:
                self._set_state(
                    "DISCONNECTED", ts, f"Disconnected (reason {code})", reason=f"reason {code}", preserve_since_if_same=True
                )
            return self.info

        if _RE_LOST_REASON.search(text):
            self._set_state("DISCONNECTED", ts, "Lost connection", reason="Lost connection", preserve_since_if_same=True)
            return self.info

        if _RE_CONN_LOST.search(text):
            # Roblox logs Client:Disconnect / Connection lost right before server swap during normal teleports.
            if self.info.state in ("TELEPORTING", "JOINING"):
                self.info.last_event_text = "Server transition disconnect"
            else:
                self._set_state("DISCONNECTED", ts, "Connection lost", reason="Connection lost", preserve_since_if_same=True)
            return self.info

        if _RE_ERROR_PROMPT.search(text):
            self._set_state("DISCONNECTED", ts, "ErrorPrompt detected", reason="ErrorPrompt", preserve_since_if_same=True)
            return self.info

        if _RE_HOME_APP.search(text):
            self._set_state("HOME_APP", ts, "Returned to Roblox App", reason="Returned to Roblox App", preserve_since_if_same=True)
            return self.info

        return self.info

    def poll_file(self, path: Path | None, now: float | None = None) -> LogState:
        ts = time.monotonic() if now is None else now
        if path is None or not path.exists():
            return self.info

        try:
            resolved = path.resolve()
        except OSError:
            resolved = path

        if self._current_path != resolved:
            self.reset(now=ts)
            self._current_path = resolved

        try:
            size = resolved.stat().st_size
            if size < self._offset:
                self._offset = 0
                self._remainder = ""
            if size == self._offset:
                return self.info
            with open(resolved, "r", encoding="utf-8", errors="replace") as fh:
                fh.seek(self._offset)
                chunk = fh.read()
                self._offset = fh.tell()
        except OSError:
            return self.info

        data = self._remainder + chunk
        lines = data.splitlines(keepends=True)
        if lines and not lines[-1].endswith(("\n", "\r")):
            self._remainder = lines.pop()
        else:
            self._remainder = ""

        for raw_line in lines:
            self.feed_line(raw_line, now=ts)
        return self.info


def is_admin() -> bool:
    """Return True when running with Windows Administrator privileges."""
    if os.name != "nt":
        return False
    try:
        return bool(ctypes.windll.shell32.IsUserAnAdmin())
    except (AttributeError, OSError):
        return False


def get_visible_roblox_window_pids(candidate_pids: list[int]) -> list[int]:
    """Return sorted subset of candidate PIDs that own at least one visible Win32 window."""
    if os.name != "nt" or not candidate_pids:
        return []
    target = set(candidate_pids)
    visible: set[int] = set()
    try:
        wnd_enum_proc = ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_void_p)

        def _cb(hwnd: int, _lparam: int) -> bool:
            if ctypes.windll.user32.IsWindowVisible(hwnd):
                pid = ctypes.c_ulong()
                ctypes.windll.user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
                if pid.value in target:
                    visible.add(pid.value)
            return True

        ctypes.windll.user32.EnumWindows(wnd_enum_proc(_cb), 0)
    except (AttributeError, OSError):
        return []
    return sorted(visible)


def is_tray_or_crash_stub_log(path: Path) -> bool:
    """Return True for background Tray or failed deeplink stub logs without game joins."""
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            head = fh.read(3072)
    except OSError:
        return False

    if "! Joining game" in head or "launchUGCGame" in head:
        return False
    return (
        "AppState/Tray" in head
        or "[FLog::Systray] Systray initialized in sync mode" in head
        or "Failed to send deeplink" in head
    )


def find_latest_roblox_log(log_dir: Path | None = None) -> Path | None:
    """Return newest non-CrashHandler, non-Tray Roblox Player log file, if any."""
    target = log_dir or default_log_dir()
    if not target.exists():
        return None
    candidates: list[tuple[float, Path]] = []
    try:
        for entry in target.iterdir():
            name = entry.name
            if (
                entry.is_file()
                and name.endswith(".log")
                and "Player" in name
                and "CrashHandler" not in name
                and "Installer" not in name
            ):
                try:
                    candidates.append((entry.stat().st_mtime, entry))
                except OSError:
                    continue
    except OSError:
        return None
    if not candidates:
        return None
    candidates.sort(key=lambda item: item[0], reverse=True)
    for _, log_path in candidates:
        if not is_tray_or_crash_stub_log(log_path):
            return log_path
    return None


def get_roblox_pids() -> list[int]:
    """Return active PIDs for RobloxPlayerBeta.exe using Windows tasklist."""
    try:
        proc = subprocess.run(
            ["tasklist", "/FI", "IMAGENAME eq RobloxPlayerBeta.exe", "/FO", "CSV", "/NH"],
            capture_output=True,
            text=True,
            timeout=5,
            creationflags=_CREATE_NO_WINDOW,
        )
    except (OSError, subprocess.SubprocessError):
        return []

    pids: list[int] = []
    reader = csv.reader(io.StringIO(proc.stdout or ""))
    for row in reader:
        if len(row) >= 2 and row[0].lower() == "robloxplayerbeta.exe":
            try:
                pids.append(int(row[1].strip()))
            except ValueError:
                continue
    return pids


def kill_roblox_processes() -> tuple[bool, str]:
    """Force-close RobloxPlayerBeta.exe and RobloxCrashHandler.exe on Windows."""
    access_denied = False
    for exe in ("RobloxPlayerBeta.exe", "RobloxCrashHandler.exe"):
        try:
            proc = subprocess.run(
                ["taskkill", "/F", "/IM", exe],
                capture_output=True,
                text=True,
                timeout=5,
                creationflags=_CREATE_NO_WINDOW,
            )
            combined = f"{proc.stdout or ''}\n{proc.stderr or ''}".lower()
            if proc.returncode != 0 and ("access is denied" in combined or "ถูกปฏิเสธ" in combined):
                access_denied = True
        except (OSError, subprocess.SubprocessError):
            continue
    if access_denied:
        return False, "Access is denied (Roblox is running as Administrator)"
    return True, ""


def check_internet(host: str = "www.roblox.com", port: int = 443, timeout: float = 3.0) -> bool:
    """Check whether TCP connection to roblox.com succeeds."""
    try:
        with socket.create_connection((host, port), timeout=timeout):
            return True
    except OSError:
        return False


_RE_EXE_PATH = re.compile(r"([A-Za-z]:\\[^\r\n\"]+?\.exe|\S+?\.exe)", re.IGNORECASE)


def _extract_exe_from_command(cmd: str) -> Path | None:
    """Parse an executable path from a Windows registry shell open command string."""
    raw = (cmd or "").strip()
    if not raw:
        return None
    if raw.startswith('"'):
        end = raw.find('"', 1)
        if end > 1:
            p = Path(raw[1:end].strip())
            return p if p.is_file() else None
    m = _RE_EXE_PATH.search(raw)
    if m:
        p = Path(m.group(1).strip())
        return p if p.is_file() else None
    return None


def find_roblox_player_exe(
    versions_dirs: list[Path] | None = None,
    *,
    check_registry: bool = True,
) -> Path | None:
    """Locate RobloxPlayerBeta.exe via Windows Registry or Versions directories."""
    if check_registry and os.name == "nt" and winreg is not None:
        reg_targets = (
            (winreg.HKEY_CURRENT_USER, r"Software\Classes\roblox\shell\open\command"),
            (winreg.HKEY_CURRENT_USER, r"Software\Classes\roblox-player\shell\open\command"),
            (winreg.HKEY_CLASSES_ROOT, r"roblox\shell\open\command"),
            (winreg.HKEY_CLASSES_ROOT, r"roblox-player\shell\open\command"),
        )
        for hive, subkey in reg_targets:
            try:
                with winreg.OpenKey(hive, subkey) as key:
                    cmd_val, _ = winreg.QueryValueEx(key, "")
                exe = _extract_exe_from_command(str(cmd_val))
                if exe is not None:
                    return exe
            except OSError:
                continue

    if versions_dirs is not None:
        roots = list(versions_dirs)
    else:
        local_app = os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
        roots = [
            Path(local_app) / "Roblox" / "Versions",
            Path(r"C:\Program Files (x86)\Roblox\Versions"),
        ]

    exes: list[tuple[float, Path]] = []
    for root in roots:
        if not root.exists():
            continue
        try:
            for entry in root.iterdir():
                if entry.is_dir() and entry.name.lower().startswith("version-"):
                    candidate = entry / "RobloxPlayerBeta.exe"
                    try:
                        if candidate.is_file():
                            exes.append((candidate.stat().st_mtime, candidate))
                    except OSError:
                        continue
        except OSError:
            continue

    if not exes:
        return None
    exes.sort(key=lambda item: item[0], reverse=True)
    return exes[0][1]


def launch_roblox_uri(
    uri: str,
    *,
    exe_finder: Callable[[], Path | None] = find_roblox_player_exe,
    popen_fn: Callable[..., object] = subprocess.Popen,
    startfile_fn: Callable[[str], None] | None = None,
) -> None:
    """Launch a validated roblox:// URI directly via RobloxPlayerBeta.exe when installed."""
    if not uri.startswith("roblox://"):
        raise ValueError(f"Refusing to open non-roblox URI: {uri!r}")
    exe = exe_finder()
    if exe is not None:
        popen_fn([str(exe), uri], cwd=str(exe.parent))
        return
    opener = startfile_fn or getattr(os, "startfile", None)
    if opener is None:
        raise RuntimeError("No Roblox executable or os.startfile handler available")
    opener(uri)


@dataclass
class WatchdogSnapshot:
    status: str = "STOPPED"
    pids: list[int] = field(default_factory=list)
    visible_pids: list[int] = field(default_factory=list)
    is_admin: bool = False
    player_exe: str = ""
    log_file: str = ""
    log_state: str = "UNKNOWN"
    place_id: str = ""
    universe_id: str = ""
    rejoin_count: int = 0
    last_event: str = "Idle"
    launch_uri: str = ""


class WatchdogController:
    """Coordinates process checks, log parsing, grace timers, and automatic relaunch."""

    def __init__(
        self,
        config: dict,
        *,
        log_dir: Path | None = None,
        get_pids_fn: Callable[[], list[int]] = get_roblox_pids,
        get_visible_pids_fn: Callable[[list[int]], list[int]] | None = None,
        kill_fn: Callable[[], object] = kill_roblox_processes,
        launch_fn: Callable[[str], None] = launch_roblox_uri,
        internet_fn: Callable[[], bool] = check_internet,
        clock_fn: Callable[[], float] = time.monotonic,
        sleep_fn: Callable[[float], None] = time.sleep,
        on_log: Callable[[str], None] | None = None,
        on_status: Callable[[WatchdogSnapshot], None] | None = None,
        post_kill_delay_sec: float = 1.0,
    ) -> None:
        self._lock = threading.Lock()
        self.config = dict(DEFAULT_CONFIG)
        self.config.update(config)
        self._log_dir = log_dir or default_log_dir()
        self._get_pids = get_pids_fn
        if get_visible_pids_fn is not None:
            self._get_visible_pids = get_visible_pids_fn
        elif get_pids_fn is get_roblox_pids:
            self._get_visible_pids = get_visible_roblox_window_pids
        else:
            self._get_visible_pids = lambda p: list(p)
        self._kill = kill_fn
        self._launch = launch_fn
        self._check_internet = internet_fn
        self._clock = clock_fn
        self._sleep = sleep_fn
        self._on_log = on_log
        self._on_status = on_status
        self._post_kill_delay = post_kill_delay_sec

        now = self._clock()
        self._parser = LogStateParser(now=now)
        self._stop_event = threading.Event()
        self._thread: threading.Thread | None = None
        self._running = False
        self._rejoin_count = 0
        self._last_relaunch_at: float | None = None
        self._tray_since: float | None = None
        self._offline_logged = False
        self._admin_warned = False
        self._status = "STOPPED"
        self._last_event = "Idle"
        self._last_pids: list[int] = []
        self._last_visible_pids: list[int] = []
        self._last_log_name = ""

    def update_config(self, config: dict) -> None:
        with self._lock:
            self.config.update(config)

    @property
    def running(self) -> bool:
        return self._running

    def _emit_log(self, message: str) -> None:
        if self._on_log:
            try:
                self._on_log(message)
            except Exception:
                pass

    def _emit_status(self, snap: WatchdogSnapshot) -> None:
        if self._on_status:
            try:
                self._on_status(snap)
            except Exception:
                pass

    def _current_uri(self) -> str:
        return build_launch_uri(
            str(self.config.get("place_id") or DEFAULT_PLACE_ID),
            str(self.config.get("private_server_url") or ""),
        )

    def _build_snapshot(self, status_override: str | None = None) -> WatchdogSnapshot:
        try:
            uri = self._current_uri()
        except ValueError:
            uri = ""
        exe = find_roblox_player_exe()
        return WatchdogSnapshot(
            status=status_override or self._status,
            pids=list(self._last_pids),
            visible_pids=list(self._last_visible_pids),
            is_admin=is_admin(),
            player_exe=str(exe) if exe is not None else "",
            log_file=self._last_log_name,
            log_state=self._parser.info.state,
            place_id=self._parser.info.place_id or str(self.config.get("place_id") or ""),
            universe_id=self._parser.info.universe_id,
            rejoin_count=self._rejoin_count,
            last_event=self._last_event,
            launch_uri=uri,
        )

    def inspect_snapshot(self) -> WatchdogSnapshot:
        """Perform a read-only inspection of running Roblox processes and newest log."""
        with self._lock:
            now = self._clock()
            pids = self._get_pids()
            vis_pids = self._get_visible_pids(pids)
            log_path = find_latest_roblox_log(self._log_dir)
            info = self._parser.poll_file(log_path, now=now)
            self._last_pids = pids
            self._last_visible_pids = vis_pids
            self._last_log_name = log_path.name if log_path else ""
            if not self._running:
                status = "STOPPED"
            elif not pids:
                status = "NOT_RUNNING"
            elif not vis_pids:
                status = "TRAY_ONLY"
            else:
                status = info.state
            snap = self._build_snapshot(status)
            if pids and not vis_pids:
                snap.log_state = "TRAY_ONLY"
            return snap

    def _cooldown_remaining(self, now: float) -> float:
        if self._last_relaunch_at is None:
            return 0.0
        cd = float(self.config.get("relaunch_cooldown_sec", 45))
        return max(0.0, cd - (now - self._last_relaunch_at))

    def _trigger_relaunch(
        self,
        reason: str,
        pids: list[int],
        now: float,
        *,
        force_kill: bool = True,
        bypass_cooldown: bool = False,
    ) -> bool:
        if self.config.get("require_internet", True) and not self._check_internet():
            self._status = "OFFLINE"
            self._last_event = "Waiting for internet connection"
            if not self._offline_logged:
                self._emit_log("Offline: waiting for connection before rejoining...")
                self._offline_logged = True
            return False

        self._offline_logged = False
        if not bypass_cooldown:
            rem = self._cooldown_remaining(now)
            if rem > 0:
                self._status = "COOLDOWN"
                self._last_event = f"{reason} (cooldown {int(rem)}s)"
                return False

        uri = self._current_uri()
        self._emit_log(f"Rejoining Anime Adventures ({reason}) -> {uri}")
        if pids and force_kill:
            kill_res = self._kill()
            kill_ok = True
            if isinstance(kill_res, tuple) and len(kill_res) >= 1:
                kill_ok = bool(kill_res[0])
            if self._post_kill_delay > 0:
                waited = 0.0
                step_s = 0.25
                while waited < 3.0:
                    self._sleep(step_s)
                    waited += step_s
                    if not self._get_pids():
                        break
            remaining = self._get_pids() if (not kill_ok or self._post_kill_delay > 0) else []
            if (not kill_ok or self._post_kill_delay > 0) and remaining:
                self._status = "NEED_ADMIN"
                self._last_event = "Access Denied: Roblox runs as Admin — click 'Run as Admin'"
                if not self._admin_warned:
                    self._emit_log(
                        "Access denied closing elevated Roblox process. Click 'Run as Admin' or open Start_AutoRejoin_Admin.bat."
                    )
                    self._admin_warned = True
                return False

        self._launch(uri)
        self._last_relaunch_at = now
        self._rejoin_count += 1
        self._admin_warned = False
        self._tray_since = None
        self._status = "LAUNCHING"
        self._last_event = f"Relaunched: {reason}"
        self._parser.reset(now=now, initial_state="JOINING")
        return True

    def rejoin_now(self, reason: str = "Manual rejoin") -> WatchdogSnapshot:
        """Immediately relaunch Roblox into configured target game (bypasses cooldown)."""
        with self._lock:
            now = self._clock()
            pids = self._get_pids()
            vis_pids = self._get_visible_pids(pids)
            self._last_pids = pids
            self._last_visible_pids = vis_pids
            self._trigger_relaunch(reason, pids, now, force_kill=bool(pids), bypass_cooldown=True)
            snap = self._build_snapshot()
        self._emit_status(snap)
        return snap

    def step(self) -> WatchdogSnapshot:
        """Evaluate a single watchdog cycle safely and return updated snapshot."""
        with self._lock:
            now = self._clock()
            pids = self._get_pids()
            vis_pids = self._get_visible_pids(pids)
            self._last_pids = pids
            self._last_visible_pids = vis_pids
            log_path = find_latest_roblox_log(self._log_dir)
            self._last_log_name = log_path.name if log_path else ""

            if not pids:
                self._tray_since = None
                self._admin_warned = False
                self._status = "NOT_RUNNING"
                self._trigger_relaunch("Roblox closed / crashed", pids, now, force_kill=False)
                snap = self._build_snapshot()
            elif not vis_pids:
                if self._tray_since is None:
                    self._tray_since = now
                tray_elapsed = max(0.0, now - self._tray_since)
                tray_grace = float(self.config.get("tray_grace_sec", 6))
                self._status = "TRAY_ONLY"
                self._last_event = f"Roblox in Tray only (no window) ({int(tray_elapsed)}s/{int(tray_grace)}s)"
                if tray_elapsed >= tray_grace:
                    self._trigger_relaunch("Roblox in Tray only (no game window)", pids, now, force_kill=True)
                snap = self._build_snapshot()
            else:
                self._tray_since = None
                info = self._parser.poll_file(log_path, now=now)
                elapsed = max(0.0, now - info.state_since)

                disc_grace = float(self.config.get("disconnect_grace_sec", 12))
                tp_grace = float(self.config.get("teleport_grace_sec", 25))
                join_timeout = float(self.config.get("join_timeout_sec", 70))

                if info.state == "IN_GAME":
                    self._offline_logged = False
                    self._status = "IN_GAME"
                    self._last_event = info.last_event_text
                elif info.state == "TELEPORTING":
                    self._status = "TELEPORTING"
                    self._last_event = f"{info.last_event_text} ({int(elapsed)}s/{int(tp_grace)}s)"
                    if elapsed >= tp_grace:
                        self._trigger_relaunch("Teleport timed out", pids, now)
                elif info.state == "DISCONNECTED":
                    self._status = "DISCONNECTED"
                    self._last_event = f"{info.last_event_text} ({int(elapsed)}s/{int(disc_grace)}s)"
                    if elapsed >= disc_grace:
                        why = f"Disconnected ({info.last_reason})" if info.last_reason else "Disconnected"
                        self._trigger_relaunch(why, pids, now)
                elif info.state == "HOME_APP":
                    self._status = "HOME_APP"
                    self._last_event = f"On Roblox Home App ({int(elapsed)}s/{int(disc_grace)}s)"
                    if elapsed >= disc_grace:
                        self._trigger_relaunch("Stuck on Roblox Home App", pids, now)
                else:  # JOINING or UNKNOWN
                    self._status = info.state
                    self._last_event = f"Waiting for connection ({int(elapsed)}s/{int(join_timeout)}s)"
                    if elapsed >= join_timeout:
                        self._trigger_relaunch("Join/Load timed out", pids, now)

                snap = self._build_snapshot()

        self._emit_status(snap)
        return snap

    def start(self) -> None:
        if self._running:
            return
        self._running = True
        self._stop_event.clear()
        self._parser.reset(now=self._clock())
        self._emit_log(f"Watchdog started -> Target PlaceId {self.config.get('place_id')}")

        def _loop() -> None:
            while not self._stop_event.is_set():
                try:
                    self.step()
                except Exception as exc:
                    self._last_event = f"Error: {exc}"
                    self._emit_log(f"Watchdog error: {exc}")
                interval = max(1.0, float(self.config.get("check_interval_sec", 3)))
                self._stop_event.wait(interval)

        self._thread = threading.Thread(target=_loop, name="AAAutoRejoinWatchdog", daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._running = False
        self._stop_event.set()
        self._status = "STOPPED"
        self._last_event = "Stopped by user"
        self._emit_log("Watchdog stopped.")
        snap = self._build_snapshot("STOPPED")
        self._emit_status(snap)


# ============================================================================
# Multi-Account Per-PID Helpers, Log Metadata Matching & Controller
# ============================================================================


def kill_roblox_pid(pid: int) -> tuple[bool, str]:
    """Force-close a single RobloxPlayerBeta PID on Windows without touching other windows."""
    if pid <= 0:
        return True, ""
    try:
        proc = subprocess.run(
            ["taskkill", "/F", "/PID", str(pid)],
            capture_output=True,
            text=True,
            timeout=5,
            creationflags=_CREATE_NO_WINDOW,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return False, str(exc)

    combined = f"{proc.stdout or ''}\n{proc.stderr or ''}".lower()
    if proc.returncode != 0:
        if "access is denied" in combined or "ถูกปฏิเสธ" in combined:
            return False, "Access is denied (Roblox is running as Administrator)"
        if "not found" in combined or "ไม่พบ" in combined or "no running instance" in combined:
            return True, ""
        return False, combined.strip() or f"taskkill exited with {proc.returncode}"
    return True, ""


def get_process_creation_time(pid: int) -> float | None:
    """Return Windows process creation time as Unix epoch seconds, or None if unavailable."""
    if os.name != "nt" or pid <= 0:
        return None
    try:
        from ctypes import wintypes

        class _FILETIME(ctypes.Structure):
            _fields_ = [("dwLowDateTime", wintypes.DWORD), ("dwHighDateTime", wintypes.DWORD)]

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel32.OpenProcess.restype = wintypes.HANDLE
        kernel32.GetProcessTimes.argtypes = [
            wintypes.HANDLE,
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
        ]
        kernel32.GetProcessTimes.restype = wintypes.BOOL
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        kernel32.CloseHandle.restype = wintypes.BOOL

        handle = kernel32.OpenProcess(0x1000, False, pid)
        if not handle:
            return None
        try:
            creation = _FILETIME()
            exit_t = _FILETIME()
            kernel_t = _FILETIME()
            user_t = _FILETIME()
            if not kernel32.GetProcessTimes(
                handle, ctypes.byref(creation), ctypes.byref(exit_t), ctypes.byref(kernel_t), ctypes.byref(user_t)
            ):
                return None
            ticks = (creation.dwHighDateTime << 32) | creation.dwLowDateTime
            return (ticks / 10_000_000.0) - 11644473600.0
        finally:
            kernel32.CloseHandle(handle)
    except Exception:
        return None


def launch_roblox_protocol(
    uri: str,
    *,
    exe_finder: Callable[[], Path | None] = find_roblox_player_exe,
    popen_fn: Callable[..., object] = subprocess.Popen,
    startfile_fn: Callable[[str], None] | None = None,
    clear_shared_cookies: bool = True,
    clear_cookies_fn: Callable[[], bool] = clear_roblox_shared_cookies,
) -> int | None:
    """Launch a validated roblox:// or roblox-player: URI and return spawned PID if known."""
    if not uri.startswith(("roblox://", "roblox-player:")):
        raise ValueError(f"Refusing to open invalid Roblox URI: {uri!r}")
    if uri.startswith("roblox-player:") and clear_shared_cookies:
        try:
            clear_cookies_fn()
        except Exception:
            pass
    exe = exe_finder()
    if exe is not None:
        proc = popen_fn([str(exe), uri], cwd=str(exe.parent))
        pid = getattr(proc, "pid", None)
        return int(pid) if isinstance(pid, int) and pid > 0 else None
    opener = startfile_fn or getattr(os, "startfile", None)
    if opener is None:
        raise RuntimeError("No Roblox executable or os.startfile handler available")
    opener(uri)
    return None


@dataclass
class LogFileMetadata:
    path: Path
    mtime: float
    created_utc: float | None = None
    btid: str = ""
    rbxuid: str = ""
    is_tray: bool = False


def scan_roblox_log_metadata(path: Path) -> LogFileMetadata:
    """Extract launch tracker ID (websiteBTId) and authenticated user ID (Engine => Native rbxuid) from a log."""
    try:
        mtime = path.stat().st_mtime
    except OSError:
        mtime = 0.0

    created_utc: float | None = None
    m_ts = _RE_LOG_FILENAME_TS.search(path.name)
    if m_ts:
        try:
            created_utc = datetime.strptime(m_ts.group(1), "%Y%m%dT%H%M%S").replace(tzinfo=timezone.utc).timestamp()
        except ValueError:
            created_utc = None

    head = ""
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            head = fh.read(32768)
    except OSError:
        return LogFileMetadata(path=path, mtime=mtime, created_utc=created_utc)

    is_tray = False
    if "! Joining game" not in head and "launchUGCGame" not in head:
        is_tray = (
            "AppState/Tray" in head
            or "[FLog::Systray] Systray initialized in sync mode" in head
            or "Failed to send deeplink" in head
        )

    btid_matches = _RE_WEBSITE_BTID.findall(head)
    btid = btid_matches[-1] if btid_matches else ""

    uid_matches = _RE_ENGINE_RBXUID.findall(head)
    rbxuid = uid_matches[-1] if uid_matches else ""

    return LogFileMetadata(
        path=path,
        mtime=mtime,
        created_utc=created_utc,
        btid=btid,
        rbxuid=rbxuid,
        is_tray=is_tray,
    )


def list_roblox_player_logs(log_dir: Path | None = None, *, limit: int = 40) -> list[LogFileMetadata]:
    """Return metadata for recent non-Tray Roblox Player logs sorted newest-first."""
    target = log_dir or default_log_dir()
    if not target.exists():
        return []
    candidates: list[tuple[float, Path]] = []
    try:
        for entry in target.iterdir():
            name = entry.name
            if (
                entry.is_file()
                and name.endswith(".log")
                and "Player" in name
                and "CrashHandler" not in name
                and "Installer" not in name
            ):
                try:
                    candidates.append((entry.stat().st_mtime, entry))
                except OSError:
                    continue
    except OSError:
        return []

    candidates.sort(key=lambda item: item[0], reverse=True)
    results: list[LogFileMetadata] = []
    for _, log_path in candidates[: max(1, limit)]:
        meta = scan_roblox_log_metadata(log_path)
        if not meta.is_tray:
            results.append(meta)
    return results


def get_roblox_version_name(exe_path: str | Path | None = None) -> str:
    """Return the Roblox `version-...` folder name for the installed player executable."""
    p = Path(exe_path) if exe_path else find_roblox_player_exe()
    if p is None:
        return ""
    parent = p.parent.name
    if parent.lower().startswith("version-"):
        return parent
    return ""


def parse_target_override(raw: str, default_place_id: str = DEFAULT_PLACE_ID) -> tuple[str, str]:
    """Parse a Place ID, Roblox experience URL, or private server code/link into (place_id, ps_url)."""
    text = (raw or "").strip()
    fallback_pid = str(default_place_id or DEFAULT_PLACE_ID).strip() or DEFAULT_PLACE_ID
    if not text:
        return fallback_pid, ""
    if text.isdigit():
        return text, ""
    if "/share" in text.lower() and "code=" in text.lower():
        return fallback_pid, text
    if "://" in text or "roblox.com" in text.lower():
        m_game = re.search(r"/games/(\d+)", text)
        pid = m_game.group(1) if m_game else fallback_pid
        ps_code = extract_private_server_code(text)
        return pid, (text if ps_code else "")
    ps_code = extract_private_server_code(text)
    if ps_code:
        return fallback_pid, text
    raise ValueError(f"Invalid target override {raw!r}: enter a Place ID, Roblox URL, or private server code")


@dataclass
class AccountSnapshot:
    account_id: str
    label: str
    username: str = ""
    user_id: str = ""
    enabled: bool = True
    status: str = "STOPPED"
    pid: int | None = None
    window_visible: bool = False
    log_file: str = ""
    place_id: str = ""
    rejoin_count: int = 0
    last_event: str = "Idle"
    launch_uri: str = ""
    last_used_at: float = 0.0


@dataclass
class MultiWatchdogSnapshot:
    running: bool = False
    overall_status: str = "STOPPED"
    is_admin: bool = False
    multi_lock_status: str = "DISABLED"
    multi_lock_detail: str = ""
    player_exe: str = ""
    all_pids: list[int] = field(default_factory=list)
    visible_pids: list[int] = field(default_factory=list)
    accounts: list[AccountSnapshot] = field(default_factory=list)


@dataclass
class _AccountSlot:
    profile: AccountProfile
    parser: LogStateParser
    pid: int | None = None
    log_path: Path | None = None
    retired_logs: set[Path] = field(default_factory=set)
    launch_btid: str = ""
    launched_wall: float = 0.0
    status: str = "STOPPED"
    rejoin_count: int = 0
    last_relaunch_at: float | None = None
    tray_since: float | None = None
    last_event: str = "Idle"
    last_redacted_uri: str = ""
    auth_failed: bool = False
    admin_warned: bool = False
    offline_logged: bool = False
    just_entered_game: bool = False
    consecutive_failures: int = 0
    in_game_since: float | None = None


class MultiWatchdogController:
    """Monitors and relaunches multiple Roblox accounts independently by PID and per-instance log."""

    def __init__(
        self,
        config: dict,
        accounts: list[AccountProfile] | None = None,
        *,
        auth_client: RobloxAuthClient | None = None,
        cookie_getter: Callable[[AccountProfile], str] | None = None,
        multi_guard: MultiInstanceGuard | None = None,
        log_dir: Path | None = None,
        get_pids_fn: Callable[[], list[int]] = get_roblox_pids,
        get_visible_pids_fn: Callable[[list[int]], list[int]] | None = None,
        get_pid_ctime_fn: Callable[[int], float | None] | None = None,
        kill_pid_fn: Callable[[int], tuple[bool, str]] = kill_roblox_pid,
        launch_protocol_fn: Callable[[str], int | None] = launch_roblox_protocol,
        internet_fn: Callable[[], bool] = check_internet,
        tile_windows_fn: Callable[[list[int], dict[int, str] | None], int] = arrange_roblox_windows,
        webhook_fn: Callable[[str, str, str, int], object] | None = None,
        clear_cookies_fn: Callable[[], bool] | None = None,
        clock_fn: Callable[[], float] = time.monotonic,
        wall_clock_fn: Callable[[], float] = time.time,
        sleep_fn: Callable[[float], None] = time.sleep,
        on_log: Callable[[str], None] | None = None,
        on_status: Callable[[MultiWatchdogSnapshot], None] | None = None,
        on_profile_updated: Callable[[], None] | None = None,
        post_kill_delay_sec: float = 1.0,
    ) -> None:
        self._lock = threading.Lock()
        self.config = dict(DEFAULT_CONFIG)
        self.config.update(config)
        self._auth = auth_client or RobloxAuthClient()
        self._cookie_getter = cookie_getter
        self._multi_guard = multi_guard or MultiInstanceGuard()
        self._log_dir = log_dir or default_log_dir()
        self._get_pids = get_pids_fn
        if get_visible_pids_fn is not None:
            self._get_visible_pids = get_visible_pids_fn
        elif get_pids_fn is get_roblox_pids:
            self._get_visible_pids = get_visible_roblox_window_pids
        else:
            self._get_visible_pids = lambda p: list(p)
        if get_pid_ctime_fn is not None:
            self._get_pid_ctime = get_pid_ctime_fn
        elif get_pids_fn is get_roblox_pids:
            self._get_pid_ctime = get_process_creation_time
        else:
            self._get_pid_ctime = lambda _pid: None

        self._kill_pid = kill_pid_fn
        self._launch_protocol = launch_protocol_fn
        self._check_internet = internet_fn
        self._tile_windows = tile_windows_fn
        self._webhook_fn = webhook_fn
        if clear_cookies_fn is not None:
            self._clear_cookies: Callable[[], bool] | None = clear_cookies_fn
        elif launch_protocol_fn is launch_roblox_protocol:
            self._clear_cookies = clear_roblox_shared_cookies
        else:
            self._clear_cookies = None
        self._clock = clock_fn
        self._wall_clock = wall_clock_fn
        self._sleep = sleep_fn
        self._on_log = on_log
        self._on_status = on_status
        self._on_profile_updated = on_profile_updated
        self._post_kill_delay = post_kill_delay_sec

        self._stop_event = threading.Event()
        self._thread: threading.Thread | None = None
        self._running = False
        self._last_any_launch_at: float | None = None
        self._last_pids: list[int] = []
        self._last_visible_pids: list[int] = []

        self._slots: list[_AccountSlot] = []
        self.set_accounts(accounts or [])

    @property
    def running(self) -> bool:
        return self._running

    def update_config(self, config: dict) -> None:
        with self._lock:
            self.config.update(config)

    def set_accounts(self, accounts: list[AccountProfile]) -> None:
        with self._lock:
            now = self._clock()
            existing = {s.profile.account_id: s for s in self._slots}
            new_slots: list[_AccountSlot] = []
            for acc in accounts:
                prev = existing.get(acc.account_id)
                if prev is not None:
                    was_disabled = not prev.profile.enabled
                    cookie_changed = prev.profile.encrypted_cookie != acc.encrypted_cookie
                    prev.profile = acc
                    if cookie_changed:
                        prev.auth_failed = False
                    if not acc.enabled:
                        prev.status = "DISABLED"
                        prev.last_event = "Disabled by user"
                    elif was_disabled and prev.pid is None:
                        prev.status = "STOPPED"
                        prev.last_event = "Ready"
                    new_slots.append(prev)
                else:
                    slot = _AccountSlot(
                        profile=acc,
                        parser=LogStateParser(now=now),
                        status="DISABLED" if not acc.enabled else "STOPPED",
                        last_event="Disabled by user" if not acc.enabled else "Ready",
                    )
                    new_slots.append(slot)
            self._slots = new_slots

    def _emit_log(self, message: str) -> None:
        if self._on_log:
            try:
                self._on_log(message)
            except Exception:
                pass

    def _emit_status(self, snap: MultiWatchdogSnapshot) -> None:
        if self._on_status:
            try:
                self._on_status(snap)
            except Exception:
                pass

    def _slot_target(self, slot: _AccountSlot) -> tuple[str, str, str]:
        """Resolve effective (place_id, private_server_url, job_id) for an account slot."""
        preset: dict[str, str] | None = None
        pid_key = (slot.profile.game_preset_id or "").strip()
        if pid_key:
            for item in self.config.get("game_presets") or []:
                if isinstance(item, dict) and item.get("preset_id") == pid_key:
                    preset = item
                    break

        place_id = (
            (slot.profile.place_id or "").strip()
            or (str(preset.get("place_id") or "").strip() if preset else "")
            or str(self.config.get("place_id") or DEFAULT_PLACE_ID).strip()
        )
        ps_candidate = (
            (slot.profile.private_server_url or "").strip()
            or (str(preset.get("private_server_url") or "").strip() if preset else "")
            or str(self.config.get("private_server_url") or "").strip()
        )
        job_candidate = (slot.profile.job_id or "").strip()
        jm = (slot.profile.join_mode or "auto").strip().lower()
        if jm == "public":
            return place_id, "", ""
        if jm == "private":
            return place_id, ps_candidate, ""
        if jm == "job":
            return place_id, "", job_candidate
        return place_id, ps_candidate, job_candidate

    def _slot_place_and_ps(self, slot: _AccountSlot) -> tuple[str, str]:
        place_id, ps_url, _ = self._slot_target(slot)
        return place_id, ps_url

    def _slot_timing(self, slot: _AccountSlot) -> tuple[float, float, float, float]:
        """Resolve per-account timing overrides or fall back to global config."""
        disc = float(
            slot.profile.disconnect_grace_sec
            if slot.profile.disconnect_grace_sec is not None
            else self.config.get("disconnect_grace_sec", 12)
        )
        tp = float(
            slot.profile.teleport_grace_sec
            if slot.profile.teleport_grace_sec is not None
            else self.config.get("teleport_grace_sec", 25)
        )
        cd = float(
            slot.profile.relaunch_cooldown_sec
            if slot.profile.relaunch_cooldown_sec is not None
            else self.config.get("relaunch_cooldown_sec", 45)
        )
        join_t = float(
            slot.profile.join_timeout_sec
            if slot.profile.join_timeout_sec is not None
            else self.config.get("join_timeout_sec", 70)
        )
        return disc, tp, cd, join_t

    def _notify_webhook(self, title: str, description: str, color: int = 0x22C55E) -> None:
        url = str(self.config.get("discord_webhook_url") or "").strip()
        if not url:
            return
        if self._webhook_fn is not None:
            try:
                self._webhook_fn(url, title, description, color)
            except Exception:
                pass
            return
        threading.Thread(
            target=lambda: send_discord_webhook(url, title, description, color=color),
            daemon=True,
        ).start()

    def _run_tile_windows(self, pids: list[int], titles: dict[int, str]) -> int:
        if self._tile_windows is arrange_roblox_windows:
            return arrange_roblox_windows(
                pids,
                titles,
                monitor_index=int(self.config.get("window_monitor", 0) or 0),
                mode=str(self.config.get("window_layout_mode") or "grid"),
                custom_width=int(self.config.get("window_width", 800) or 800),
                custom_height=int(self.config.get("window_height", 600) or 600),
            )
        return self._tile_windows(pids, titles)

    def _ensure_multi_guard(self) -> None:
        if self.config.get("enable_multi_instance", True):
            status, detail = self._multi_guard.acquire()
            if status == "BLOCKED":
                self._emit_log(f"[Multi-Lock] {detail}")

    def _reconcile_bindings(self, live_pids: list[int], log_metas: list[LogFileMetadata], now: float) -> None:
        live_set = set(live_pids)
        meta_by_path = {m.path.resolve(): m for m in log_metas}

        # 1. Clear dead PIDs and retire their old logs so they are never re-parsed after relaunch
        for slot in self._slots:
            if slot.pid is not None and slot.pid not in live_set:
                if slot.log_path is not None:
                    try:
                        slot.retired_logs.add(slot.log_path.resolve())
                    except OSError:
                        slot.retired_logs.add(slot.log_path)
                    slot.log_path = None
                slot.pid = None
                slot.tray_since = None
                slot.launch_btid = ""
                slot.launched_wall = 0.0

        claimed_pids = {s.pid for s in self._slots if s.pid is not None}
        claimed_logs: set[Path] = set()
        for slot in self._slots:
            if slot.log_path is not None:
                try:
                    resolved = slot.log_path.resolve()
                except OSError:
                    resolved = slot.log_path
                claimed_logs.add(resolved)

        unclaimed_pids = [p for p in live_pids if p not in claimed_pids]
        pid_ctimes: dict[int, float | None] = {p: self._get_pid_ctime(p) for p in unclaimed_pids}

        # 2. Bind logs by exact launch_btid first (most reliable for Watchdog-launched processes)
        for slot in self._slots:
            if slot.log_path is not None or not slot.launch_btid:
                continue
            for meta in log_metas:
                resolved = meta.path.resolve()
                if resolved in claimed_logs or resolved in slot.retired_logs:
                    continue
                if meta.btid == slot.launch_btid:
                    slot.log_path = meta.path
                    slot.parser.reset(now=now)
                    claimed_logs.add(resolved)
                    if slot.pid is None and unclaimed_pids:
                        bound_pid = self._pick_pid_for_meta(meta, unclaimed_pids, pid_ctimes)
                        if bound_pid is not None:
                            slot.pid = bound_pid
                            unclaimed_pids.remove(bound_pid)
                    break

        # 3. Bind logs by exact authenticated user_id (Engine => Native rbxuid), including pre-existing windows
        for slot in self._slots:
            if slot.log_path is not None or not slot.profile.user_id:
                continue
            for idx, meta in enumerate(log_metas):
                resolved = meta.path.resolve()
                if resolved in claimed_logs or resolved in slot.retired_logs:
                    continue
                if meta.rbxuid != slot.profile.user_id:
                    continue

                if slot.pid is not None:
                    # Ensure a newly launched PID doesn't grab a stale pre-launch log
                    log_ts = meta.created_utc if meta.created_utc is not None else meta.mtime
                    if slot.launched_wall > 0 and log_ts < slot.launched_wall - 10.0:
                        continue
                    slot.log_path = meta.path
                    slot.parser.reset(now=now)
                    claimed_logs.add(resolved)
                    break

                # Attaching to an already-running Roblox window when Watchdog starts
                if slot.launched_wall == 0.0 and unclaimed_pids:
                    # Only attach using recent logs within active window count or matching process ctime
                    bound_pid = self._pick_pid_for_meta(
                        meta,
                        unclaimed_pids,
                        pid_ctimes,
                        allow_fallback_without_ctime=(idx < max(len(live_pids) + 2, 4)),
                    )
                    if bound_pid is not None:
                        slot.pid = bound_pid
                        slot.log_path = meta.path
                        slot.parser.reset(now=now)
                        unclaimed_pids.remove(bound_pid)
                        claimed_logs.add(resolved)
                        break

        # 4. Fallback for Watchdog-launched processes whose log lacks BTId/rbxuid so far
        for slot in self._slots:
            if slot.log_path is not None or slot.pid is None or slot.launched_wall <= 0:
                continue
            for meta in log_metas:
                resolved = meta.path.resolve()
                if resolved in claimed_logs or resolved in slot.retired_logs:
                    continue
                log_ts = meta.created_utc if meta.created_utc is not None else meta.mtime
                if log_ts < slot.launched_wall - 5.0:
                    continue
                if meta.btid and slot.launch_btid and meta.btid != slot.launch_btid:
                    continue
                if meta.rbxuid and slot.profile.user_id and meta.rbxuid != slot.profile.user_id:
                    continue
                slot.log_path = meta.path
                slot.parser.reset(now=now)
                claimed_logs.add(resolved)
                break

        # Keep metadata reference intact if needed later
        _ = meta_by_path

    @staticmethod
    def _pick_pid_for_meta(
        meta: LogFileMetadata,
        unclaimed_pids: list[int],
        pid_ctimes: dict[int, float | None],
        *,
        allow_fallback_without_ctime: bool = True,
    ) -> int | None:
        if not unclaimed_pids:
            return None
        if meta.created_utc is not None:
            best_pid: int | None = None
            best_diff = 30.0
            has_any_ctime = False
            for pid in unclaimed_pids:
                ct = pid_ctimes.get(pid)
                if ct is not None:
                    has_any_ctime = True
                    diff = abs(ct - meta.created_utc)
                    if diff <= best_diff:
                        best_diff = diff
                        best_pid = pid
            if has_any_ctime:
                return best_pid
        if allow_fallback_without_ctime:
            return unclaimed_pids[0]
        return None

    def _cooldown_remaining(self, slot: _AccountSlot, now: float) -> float:
        if slot.last_relaunch_at is None:
            return 0.0
        _, _, cd, _ = self._slot_timing(slot)
        return max(0.0, cd - (now - slot.last_relaunch_at))

    def _stagger_remaining(self, now: float) -> float:
        if self._last_any_launch_at is None:
            return 0.0
        stagger = max(0.0, float(self.config.get("launch_stagger_sec", 8)))
        return max(0.0, stagger - (now - self._last_any_launch_at))

    def _trigger_slot_relaunch(
        self,
        slot: _AccountSlot,
        reason: str,
        now: float,
        *,
        force_kill: bool = True,
        bypass_cooldown: bool = False,
        bypass_stagger: bool = False,
        place_id_override: str = "",
        private_server_override: str = "",
    ) -> bool:
        if not slot.profile.enabled:
            slot.status = "DISABLED"
            slot.last_event = "Disabled by user"
            return False

        if self.config.get("require_internet", True) and not self._check_internet():
            slot.status = "OFFLINE"
            slot.last_event = "Waiting for internet connection"
            if not slot.offline_logged:
                self._emit_log(f"[{slot.profile.label}] Offline: waiting for connection before rejoining...")
                slot.offline_logged = True
            return False
        slot.offline_logged = False

        if not bypass_cooldown:
            rem = self._cooldown_remaining(slot, now)
            if rem > 0:
                slot.status = "COOLDOWN"
                slot.last_event = f"{reason} (cooldown {int(rem)}s)"
                return False

        if not bypass_stagger:
            stag = self._stagger_remaining(now)
            if stag > 0:
                slot.status = "QUEUED"
                slot.last_event = f"{reason} (stagger {int(stag)}s)"
                return False

        if not bypass_cooldown and slot.profile.max_retries > 0 and slot.consecutive_failures >= slot.profile.max_retries:
            slot.profile.enabled = False
            slot.status = "DISABLED"
            slot.last_event = f"Paused: reached max retries ({slot.profile.max_retries})"
            self._emit_log(
                f"[{slot.profile.label}] Auto-paused after {slot.profile.max_retries} consecutive rejoin attempts."
            )
            self._notify_webhook(
                f"Auto-Paused: {slot.profile.label}",
                f"Reached max retries ({slot.profile.max_retries}) on reason: {reason}",
                color=0xEF4444,
            )
            if self._on_profile_updated is not None:
                try:
                    self._on_profile_updated()
                except Exception:
                    pass
            return False

        if self._cookie_getter is None:
            slot.auth_failed = True
            slot.status = "AUTH_ERROR"
            slot.last_event = "No cookie store configured"
            return False

        self._ensure_multi_guard()

        place_id, ps_url, job_id = self._slot_target(slot)
        if place_id_override:
            place_id = place_id_override.strip()
        if private_server_override:
            ps_url = private_server_override.strip()
            job_id = ""
        try:
            cookie = self._cookie_getter(slot.profile)
            resolved_code = ""
            if "/share" in ps_url.lower() and "code=" in ps_url.lower():
                share_code = extract_private_server_code(ps_url)
                if share_code:
                    res_pid, res_code = self._auth.resolve_share_link(cookie, share_code)
                    if res_pid.isdigit():
                        place_id = res_pid
                    if res_code:
                        resolved_code = res_code
            ticket = self._auth.fetch_auth_ticket(cookie)
            uri, btid = build_player_protocol_uri(
                place_id,
                ticket,
                private_server_url=ps_url,
                resolved_link_code=resolved_code,
                job_id=job_id,
            )
        except RobloxAuthError as exc:
            slot.auth_failed = True
            slot.status = "AUTH_ERROR"
            slot.last_event = str(exc)
            self._emit_log(f"[{slot.profile.label}] Auth error: {exc} — update cookie.")
            self._notify_webhook(
                f"Cookie Expired: {slot.profile.label}",
                str(exc),
                color=0xEF4444,
            )
            return False
        except (RobloxTransientError, ValueError) as exc:
            slot.last_relaunch_at = now
            slot.status = "COOLDOWN"
            slot.last_event = f"Ticket error: {exc}"
            self._emit_log(f"[{slot.profile.label}] Launch aborted (keeping current state): {exc}")
            return False

        # Kill ONLY this slot's PID after confirming we have a valid auth ticket
        if slot.pid is not None and force_kill:
            target_pid = slot.pid
            kill_ok, kill_msg = self._kill_pid(target_pid)
            if self._post_kill_delay > 0:
                waited = 0.0
                step_s = 0.25
                while waited < 3.0:
                    self._sleep(step_s)
                    waited += step_s
                    if target_pid not in self._get_pids():
                        break
            still_alive = target_pid in self._get_pids() if (not kill_ok or self._post_kill_delay > 0) else False
            if (not kill_ok or self._post_kill_delay > 0) and still_alive:
                slot.status = "NEED_ADMIN"
                slot.last_event = kill_msg or "Access Denied: Roblox runs as Admin — click 'Run as Admin'"
                if not slot.admin_warned:
                    self._emit_log(
                        f"[{slot.profile.label}] Access denied closing PID {target_pid}. Click 'Run as Admin'."
                    )
                    slot.admin_warned = True
                return False

        if slot.log_path is not None:
            try:
                slot.retired_logs.add(slot.log_path.resolve())
            except OSError:
                slot.retired_logs.add(slot.log_path)
            slot.log_path = None

        redacted = redact_launch_uri(uri)
        self._emit_log(f"[{slot.profile.label}] Rejoining PlaceId {place_id} ({reason}) -> {redacted}")

        if self._clear_cookies is not None:
            try:
                self._clear_cookies()
            except Exception:
                pass

        spawned_pid = self._launch_protocol(uri)
        wall_now = self._wall_clock()

        slot.pid = spawned_pid
        slot.launch_btid = btid
        slot.launched_wall = wall_now
        slot.profile.last_used_at = wall_now
        slot.last_relaunch_at = now
        self._last_any_launch_at = now
        slot.rejoin_count += 1
        slot.in_game_since = None
        if bypass_cooldown:
            slot.consecutive_failures = 0
        else:
            slot.consecutive_failures += 1
        slot.admin_warned = False
        slot.tray_since = None
        slot.auth_failed = False
        slot.status = "LAUNCHING"
        slot.last_event = f"Relaunched: {reason}"
        slot.last_redacted_uri = redacted
        slot.parser.reset(now=now, initial_state="JOINING")
        self._notify_webhook(
            f"Rejoin: {slot.profile.label}",
            f"PlaceId: `{place_id}`\nReason: {reason}",
            color=0xF59E0B,
        )
        if self._on_profile_updated is not None:
            try:
                self._on_profile_updated()
            except Exception:
                pass
        return True

    def _compute_overall_status(self) -> str:
        enabled_slots = [s for s in self._slots if s.profile.enabled]
        if not enabled_slots:
            return "STOPPED"
        statuses = [s.status for s in enabled_slots]
        if any(st == "NEED_ADMIN" for st in statuses):
            return "NEED_ADMIN"
        if any(st == "OFFLINE" for st in statuses):
            return "OFFLINE"
        if all(st == "IN_GAME" for st in statuses):
            return "IN_GAME"
        if all(st == "AUTH_ERROR" for st in statuses):
            return "AUTH_ERROR"
        if any(st in ("DISCONNECTED", "HOME_APP", "NOT_RUNNING", "AUTH_ERROR", "TRAY_ONLY") for st in statuses):
            return "PARTIAL" if any(st == "IN_GAME" for st in statuses) else statuses[0]
        if any(st in ("LAUNCHING", "QUEUED", "JOINING", "TELEPORTING", "COOLDOWN") for st in statuses):
            return "LAUNCHING"
        return statuses[0]

    def _build_snapshot(self, *, override_stopped: bool = False) -> MultiWatchdogSnapshot:
        exe = find_roblox_player_exe()
        vis_set = set(self._last_visible_pids)
        acc_snaps: list[AccountSnapshot] = []
        for slot in self._slots:
            place_id, _ = self._slot_place_and_ps(slot)
            detected_place = slot.parser.info.place_id or place_id
            if not slot.profile.enabled:
                st = "DISABLED"
            elif override_stopped and not self._running:
                st = "STOPPED"
            else:
                st = slot.status
            acc_snaps.append(
                AccountSnapshot(
                    account_id=slot.profile.account_id,
                    label=slot.profile.label,
                    username=slot.profile.username,
                    user_id=slot.profile.user_id,
                    enabled=slot.profile.enabled,
                    status=st,
                    pid=slot.pid,
                    window_visible=(slot.pid in vis_set) if slot.pid is not None else False,
                    log_file=slot.log_path.name if slot.log_path else "",
                    place_id=detected_place,
                    rejoin_count=slot.rejoin_count,
                    last_event=slot.last_event,
                    launch_uri=slot.last_redacted_uri,
                    last_used_at=slot.profile.last_used_at,
                )
            )
        return MultiWatchdogSnapshot(
            running=self._running,
            overall_status="STOPPED" if (override_stopped and not self._running) else self._compute_overall_status(),
            is_admin=is_admin(),
            multi_lock_status=self._multi_guard.status,
            multi_lock_detail=self._multi_guard.detail,
            player_exe=str(exe) if exe is not None else "",
            all_pids=list(self._last_pids),
            visible_pids=list(self._last_visible_pids),
            accounts=acc_snaps,
        )

    def inspect_snapshot(self) -> MultiWatchdogSnapshot:
        """Read-only inspection of running processes, log files, and bound account states."""
        with self._lock:
            now = self._clock()
            live_pids = self._get_pids()
            vis_pids = self._get_visible_pids(live_pids)
            vis_set = set(vis_pids)
            self._last_pids = live_pids
            self._last_visible_pids = vis_pids

            log_metas = list_roblox_player_logs(self._log_dir)
            self._reconcile_bindings(live_pids, log_metas, now)

            for slot in self._slots:
                if not slot.profile.enabled:
                    slot.status = "DISABLED"
                    continue
                if slot.log_path is not None:
                    info = slot.parser.poll_file(slot.log_path, now=now)
                else:
                    info = slot.parser.info

                if not self._running:
                    if slot.pid is not None and slot.log_path is not None:
                        slot.status = info.state
                        slot.last_event = info.last_event_text
                    elif slot.pid is not None:
                        slot.status = "TRAY_ONLY" if slot.pid not in vis_set else "JOINING"
                        slot.last_event = f"Running PID {slot.pid}"
                    else:
                        slot.status = "STOPPED"
                else:
                    if slot.pid is None:
                        slot.status = "NOT_RUNNING"
                    elif slot.pid not in vis_set:
                        slot.status = "TRAY_ONLY"
                    elif slot.log_path is not None:
                        slot.status = info.state

            return self._build_snapshot(override_stopped=not self._running)

    def step(self) -> MultiWatchdogSnapshot:
        """Evaluate all enabled account slots independently and relaunch only unhealthy windows."""
        tile_args: tuple[list[int], dict[int, str]] | None = None
        with self._lock:
            now = self._clock()
            live_pids = self._get_pids()
            vis_pids = self._get_visible_pids(live_pids)
            vis_set = set(vis_pids)
            self._last_pids = live_pids
            self._last_visible_pids = vis_pids

            log_metas = list_roblox_player_logs(self._log_dir)
            self._reconcile_bindings(live_pids, log_metas, now)

            tray_grace = float(self.config.get("tray_grace_sec", 6))

            any_newly_in_game = False

            for slot in self._slots:
                disc_grace, tp_grace, _cd, join_timeout = self._slot_timing(slot)
                if not slot.profile.enabled:
                    slot.status = "DISABLED"
                    slot.last_event = "Disabled by user"
                    slot.in_game_since = None
                    continue
                if slot.auth_failed:
                    slot.status = "AUTH_ERROR"
                    slot.in_game_since = None
                    continue

                if slot.pid is None:
                    slot.tray_since = None
                    slot.in_game_since = None
                    slot.admin_warned = False
                    # If launched via fallback without PID, give it up to join_timeout before marking missing
                    if slot.launch_btid and slot.last_relaunch_at is not None and (now - slot.last_relaunch_at) < 12.0:
                        slot.status = "LAUNCHING"
                        slot.last_event = "Waiting for Roblox process..."
                        continue
                    slot.status = "NOT_RUNNING"
                    self._trigger_slot_relaunch(slot, "Roblox closed / crashed", now, force_kill=False)
                    continue

                if slot.pid not in vis_set:
                    slot.in_game_since = None
                    if slot.tray_since is None:
                        slot.tray_since = now
                    tray_elapsed = max(0.0, now - slot.tray_since)
                    slot.status = "TRAY_ONLY"
                    slot.last_event = f"Roblox in Tray only ({int(tray_elapsed)}s/{int(tray_grace)}s)"
                    if tray_elapsed >= tray_grace:
                        self._trigger_slot_relaunch(
                            slot, "Roblox in Tray only (no game window)", now, force_kill=True
                        )
                    continue

                slot.tray_since = None
                prev_state = slot.status
                info = slot.parser.poll_file(slot.log_path, now=now) if slot.log_path else slot.parser.info
                elapsed = max(0.0, now - info.state_since)

                if info.state == "IN_GAME":
                    slot.offline_logged = False
                    slot.consecutive_failures = 0
                    if slot.in_game_since is None:
                        slot.in_game_since = now
                    slot.status = "IN_GAME"
                    slot.last_event = info.last_event_text
                    if prev_state != "IN_GAME":
                        any_newly_in_game = True
                    if slot.profile.periodic_restart_min > 0:
                        in_game_elapsed = max(0.0, now - slot.in_game_since)
                        if in_game_elapsed >= slot.profile.periodic_restart_min * 60.0:
                            self._trigger_slot_relaunch(
                                slot,
                                f"Scheduled restart ({slot.profile.periodic_restart_min}m)",
                                now,
                                force_kill=True,
                            )
                elif info.state == "TELEPORTING":
                    slot.in_game_since = None
                    slot.status = "TELEPORTING"
                    slot.last_event = f"{info.last_event_text} ({int(elapsed)}s/{int(tp_grace)}s)"
                    if elapsed >= tp_grace:
                        self._trigger_slot_relaunch(slot, "Teleport timed out", now, force_kill=True)
                elif info.state == "DISCONNECTED":
                    slot.in_game_since = None
                    slot.status = "DISCONNECTED"
                    effective_grace = min(disc_grace, 3.0) if info.same_account_conflict else disc_grace
                    slot.last_event = f"{info.last_event_text} ({int(elapsed)}s/{int(effective_grace)}s)"
                    if elapsed >= effective_grace:
                        if info.same_account_conflict:
                            why = "Same account conflict (273/276) — relaunching with isolated AuthTicket"
                        else:
                            why = f"Disconnected ({info.last_reason})" if info.last_reason else "Disconnected"
                        self._trigger_slot_relaunch(slot, why, now, force_kill=True)
                elif info.state == "HOME_APP":
                    slot.in_game_since = None
                    slot.status = "HOME_APP"
                    slot.last_event = f"On Roblox Home App ({int(elapsed)}s/{int(disc_grace)}s)"
                    if elapsed >= disc_grace:
                        self._trigger_slot_relaunch(slot, "Stuck on Roblox Home App", now, force_kill=True)
                else:
                    slot.in_game_since = None
                    slot.status = info.state
                    slot.last_event = f"Waiting for connection ({int(elapsed)}s/{int(join_timeout)}s)"
                    if elapsed >= join_timeout:
                        self._trigger_slot_relaunch(slot, "Join/Load timed out", now, force_kill=True)

            if any_newly_in_game and len(self._slots) > 1 and self._clear_cookies is not None:
                try:
                    self._clear_cookies()
                except Exception:
                    pass

            if any_newly_in_game and self.config.get("auto_tile_windows", False):
                pids_to_tile = [s.pid for s in self._slots if s.pid is not None and s.pid in vis_set]
                titles = {s.pid: s.profile.label for s in self._slots if s.pid is not None}
                if pids_to_tile:
                    tile_args = (pids_to_tile, titles)

            snap = self._build_snapshot()

        if tile_args is not None:
            try:
                self._run_tile_windows(tile_args[0], tile_args[1])
            except Exception:
                pass

        self._emit_status(snap)
        return snap

    def rejoin_account(
        self,
        account_id: str,
        reason: str = "Manual rejoin",
        *,
        place_id_override: str = "",
        private_server_override: str = "",
    ) -> MultiWatchdogSnapshot:
        """Immediately relaunch a single account (bypasses cooldown and stagger)."""
        profile_changed = False
        with self._lock:
            now = self._clock()
            live_pids = self._get_pids()
            vis_pids = self._get_visible_pids(live_pids)
            self._last_pids = live_pids
            self._last_visible_pids = vis_pids
            log_metas = list_roblox_player_logs(self._log_dir)
            self._reconcile_bindings(live_pids, log_metas, now)

            target = next((s for s in self._slots if s.profile.account_id == account_id), None)
            if target is not None:
                target.auth_failed = False
                target.consecutive_failures = 0
                if not target.profile.enabled:
                    target.profile.enabled = True
                    profile_changed = True
                self._trigger_slot_relaunch(
                    target,
                    reason,
                    now,
                    force_kill=(target.pid is not None),
                    bypass_cooldown=True,
                    bypass_stagger=True,
                    place_id_override=place_id_override,
                    private_server_override=private_server_override,
                )
            snap = self._build_snapshot(override_stopped=not self._running)
        if profile_changed and self._on_profile_updated is not None:
            try:
                self._on_profile_updated()
            except Exception:
                pass
        self._emit_status(snap)
        return snap

    def launch_selected(
        self,
        account_ids: list[str],
        *,
        place_id_override: str = "",
        private_server_override: str = "",
        reason: str = "Queued Launch",
        stagger: bool = True,
    ) -> MultiWatchdogSnapshot:
        """Launch or rejoin a selected subset of accounts sequentially with optional stagger."""
        with self._lock:
            known_ids = {s.profile.account_id for s in self._slots}
        ordered = [aid for aid in account_ids if aid in known_ids]
        stagger_sec = max(0.0, float(self.config.get("launch_stagger_sec", 8))) if stagger else 0.0
        for idx, acc_id in enumerate(ordered):
            if idx > 0 and stagger_sec > 0:
                self._sleep(stagger_sec)
            self.rejoin_account(
                acc_id,
                reason=reason,
                place_id_override=place_id_override,
                private_server_override=private_server_override,
            )
        return self.inspect_snapshot()

    def kill_account(self, account_id: str, *, disable: bool = True) -> MultiWatchdogSnapshot:
        """Close only the selected account's Roblox window and optionally disable Auto-Rejoin for it."""
        profile_changed = False
        with self._lock:
            target = next((s for s in self._slots if s.profile.account_id == account_id), None)
            if target is not None:
                if disable and target.profile.enabled:
                    target.profile.enabled = False
                    profile_changed = True
                if target.pid is None:
                    target.status = "DISABLED" if disable else "STOPPED"
                    target.last_event = "Disabled by user" if disable else "No running PID to close"
                else:
                    pid = target.pid
                    ok, msg = self._kill_pid(pid)
                    if ok:
                        if target.log_path is not None:
                            try:
                                target.retired_logs.add(target.log_path.resolve())
                            except OSError:
                                target.retired_logs.add(target.log_path)
                            target.log_path = None
                        target.pid = None
                        target.launch_btid = ""
                        target.launched_wall = 0.0
                        target.tray_since = None
                        target.status = "DISABLED" if disable else "STOPPED"
                        target.last_event = (
                            f"Closed PID {pid} (moved to Inactive)"
                            if disable
                            else f"Closed PID {pid} by user"
                        )
                        self._emit_log(
                            f"[{target.profile.label}] Closed PID {pid}"
                            + (" and disabled Auto-Rejoin." if disable else ".")
                        )
                    else:
                        target.status = "NEED_ADMIN"
                        target.last_event = msg or "Access denied"
                        self._emit_log(f"[{target.profile.label}] Failed to close PID {pid}: {target.last_event}")
            snap = self._build_snapshot(override_stopped=not self._running)
        if profile_changed and self._on_profile_updated is not None:
            try:
                self._on_profile_updated()
            except Exception:
                pass
        self._emit_status(snap)
        return snap

    def rejoin_all(self, reason: str = "Manual Rejoin All", *, stagger: bool = True) -> MultiWatchdogSnapshot:
        """Relaunch all enabled accounts cleanly, staggering launches by default."""
        with self._lock:
            enabled_ids = [s.profile.account_id for s in self._slots if s.profile.enabled]

        stagger_sec = max(0.0, float(self.config.get("launch_stagger_sec", 8))) if stagger else 0.0
        for idx, acc_id in enumerate(enabled_ids):
            if idx > 0 and stagger_sec > 0:
                self._sleep(stagger_sec)
            self.rejoin_account(acc_id, reason=reason)
        return self.inspect_snapshot()

    def tile_windows(self) -> int:
        """Tile all visible Roblox windows (and label them with account aliases)."""
        with self._lock:
            live_pids = self._get_pids()
            vis_pids = self._get_visible_pids(live_pids)
            titles = {s.pid: s.profile.label for s in self._slots if s.pid is not None}
            ordered = [s.pid for s in self._slots if s.pid is not None and s.pid in vis_pids]
            for p in vis_pids:
                if p not in ordered:
                    ordered.append(p)
        count = self._run_tile_windows(ordered, titles)
        self._emit_log(f"Tiled {count} Roblox window(s).")
        return count

    def close_all_and_unlock_multi(self) -> tuple[str, str]:
        """Close existing Roblox processes so Watchdog can claim ROBLOX_singletonEvent."""
        ok, msg = kill_roblox_processes()
        if not ok:
            self._emit_log(f"[Multi-Lock] Cannot close existing Roblox: {msg}")
            return "BLOCKED", msg
        waited = 0.0
        while waited < 3.0 and self._get_pids():
            self._sleep(0.25)
            waited += 0.25
        status, detail = self._multi_guard.acquire()
        self._emit_log(f"[Multi-Lock] {status}: {detail}")
        snap = self.inspect_snapshot()
        self._emit_status(snap)
        return status, detail

    def start(self) -> None:
        if self._running:
            return
        self._running = True
        self._stop_event.clear()
        if self.config.get("enable_multi_instance", True):
            status, detail = self._multi_guard.acquire()
            self._emit_log(f"[Multi-Lock] {status}: {detail}")
        self._emit_log(
            f"Multi-Account Watchdog started -> {sum(1 for s in self._slots if s.profile.enabled)} enabled account(s)"
        )

        def _loop() -> None:
            while not self._stop_event.is_set():
                try:
                    self.step()
                except Exception as exc:
                    self._emit_log(f"Multi-Watchdog error: {exc}")
                interval = max(1.0, float(self.config.get("check_interval_sec", 3)))
                self._stop_event.wait(interval)

        self._thread = threading.Thread(target=_loop, name="AAMultiWatchdog", daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._running = False
        self._stop_event.set()
        for slot in self._slots:
            if slot.profile.enabled and slot.status not in ("AUTH_ERROR", "NEED_ADMIN"):
                slot.status = "STOPPED"
                slot.last_event = "Stopped by user"
        self._emit_log("Multi-Account Watchdog stopped.")
        snap = self._build_snapshot(override_stopped=True)
        self._emit_status(snap)
