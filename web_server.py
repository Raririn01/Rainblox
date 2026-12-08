"""Local loopback HTTP server and REST API for Roblox Multi-Account & Auto-Rejoin Watchdog."""
from __future__ import annotations

import ctypes
import dataclasses
import json
import mimetypes
import os
import secrets
import sys
import threading
import time
import urllib.parse
import uuid
from collections import deque
from datetime import datetime
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from multi_account import (
    QUICK_LOGIN_CONFIRM_URL,
    AccountProfile,
    AccountStore,
    MultiInstanceGuard,
    QuickLoginSession,
    RobloxAuthClient,
    RobloxAuthError,
    RobloxTransientError,
    list_monitors,
    normalize_cookie,
    send_discord_webhook,
)
from watchdog_core import (
    DEFAULT_CONFIG,
    DEFAULT_PLACE_ID,
    MultiWatchdogController,
    WatchdogController,
    build_launch_uri,
    find_roblox_player_exe,
    get_roblox_version_name,
    is_admin,
    load_config,
    normalize_game_presets,
    parse_target_override,
    save_config,
)

BASE_DIR = Path(__file__).resolve().parent
CONFIG_PATH = BASE_DIR / "config.json"
ACCOUNTS_PATH = BASE_DIR / "accounts.json"
WEB_DIR = BASE_DIR / "web"
LUAU_PATH = BASE_DIR / "auto_reconnect.lua"


def _parse_positive_int(val: Any, label: str, *, allow_zero: bool = False) -> int:
    try:
        parsed = int(float(val))
        if parsed < (0 if allow_zero else 1):
            raise ValueError
        return parsed
    except (TypeError, ValueError):
        raise ValueError(f"{label} must be >= {0 if allow_zero else 1}")


def _opt_pos_int(val: Any) -> int | None:
    if val is None or val == "":
        return None
    try:
        parsed = int(float(val))
        return parsed if parsed >= 1 else None
    except (TypeError, ValueError):
        return None


def _nonneg_int(val: Any) -> int:
    if val is None or val == "":
        return 0
    try:
        return max(0, int(float(val)))
    except (TypeError, ValueError):
        return 0


class WatchdogWebServer:
    """Thread-safe loopback HTTP + JSON API server wrapping MultiWatchdogController & WatchdogController."""

    def __init__(
        self,
        *,
        config_path: Path = CONFIG_PATH,
        accounts_path: Path = ACCOUNTS_PATH,
        web_dir: Path = WEB_DIR,
        luau_path: Path = LUAU_PATH,
        host: str = "127.0.0.1",
        port: int = 0,
        auth_client: RobloxAuthClient | None = None,
        multi_guard: MultiInstanceGuard | None = None,
        single_ctrl: WatchdogController | None = None,
        multi_ctrl: MultiWatchdogController | None = None,
        fetch_avatars: bool = True,
    ) -> None:
        self.config_path = Path(config_path)
        self.accounts_path = Path(accounts_path)
        self.web_dir = Path(web_dir).resolve()
        self.luau_path = Path(luau_path)
        self.host = host
        self.api_token = secrets.token_urlsafe(24)

        self._store_lock = threading.Lock()
        self._file_lock = threading.Lock()
        self._logs_lock = threading.Lock()
        self._ql_lock = threading.Lock()
        self._avatar_lock = threading.Lock()

        self._logs: deque[str] = deque(maxlen=400)
        self._avatars: dict[str, str] = {}
        self._ql_sessions: dict[str, QuickLoginSession] = {}
        self._fetch_avatars_enabled = fetch_avatars

        self.config = load_config(self.config_path)
        self.store = AccountStore(self.accounts_path)
        self.accounts: list[AccountProfile] = self.store.load()
        self.auth_client = auth_client or RobloxAuthClient()
        self.multi_guard = multi_guard or MultiInstanceGuard()
        if self.config.get("enable_multi_instance", True):
            self.multi_guard.acquire()

        self.single_ctrl = single_ctrl or WatchdogController(
            self.config,
            on_log=self.append_log,
        )
        self.multi_ctrl = multi_ctrl or MultiWatchdogController(
            self.config,
            self.accounts,
            auth_client=self.auth_client,
            cookie_getter=self.store.decrypt_cookie,
            multi_guard=self.multi_guard,
            on_log=self.append_log,
            on_profile_updated=self._persist_accounts_quietly,
        )

        self.last_heartbeat_at = time.monotonic()
        self.window_closed_event = threading.Event()
        self.restart_requested = False

        self._httpd: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self.port: int = port

        if self._fetch_avatars_enabled and self.accounts:
            threading.Thread(target=self.refresh_avatars, daemon=True).start()

    @property
    def url(self) -> str:
        return f"http://{self.host}:{self.port}/"

    @property
    def is_multi_mode(self) -> bool:
        with self._store_lock:
            return len(self.accounts) > 0

    def append_log(self, msg: str) -> None:
        stamp = datetime.now().strftime("%H:%M:%S")
        line = f"[{stamp}] {msg}"
        with self._logs_lock:
            self._logs.append(line)

    def _persist_accounts_quietly(self) -> None:
        with self._store_lock:
            snapshot = list(self.accounts)
        with self._file_lock:
            try:
                self.store.save(snapshot)
            except OSError:
                pass

    def refresh_avatars(self) -> None:
        if not self._fetch_avatars_enabled:
            return
        with self._store_lock:
            uids = [a.user_id for a in self.accounts if a.user_id]
        if not uids:
            return
        fetched = self.auth_client.fetch_avatar_headshots(uids)
        if fetched:
            with self._avatar_lock:
                self._avatars.update(fetched)

    def active_controller(self) -> MultiWatchdogController | WatchdogController:
        return self.multi_ctrl if self.is_multi_mode else self.single_ctrl

    def start_http(self) -> str:
        if self._httpd is not None:
            return self.url

        server_ref = self

        class _Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: object) -> None:
                return  # Keep stdout clean in desktop/CLI modes

            def _send_bytes(self, status: int, content_type: str, body: bytes) -> None:
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

            def _send_json(self, status: int, payload: Any) -> None:
                body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
                self._send_bytes(status, "application/json; charset=utf-8", body)

            def _read_json(self) -> dict[str, Any]:
                length = int(self.headers.get("Content-Length") or "0")
                if length <= 0:
                    return {}
                raw = self.rfile.read(min(length, 1024 * 1024))
                data = json.loads(raw.decode("utf-8"))
                if not isinstance(data, dict):
                    raise ValueError("Expected JSON object")
                return data

            def _verify_token(self, allow_query: bool = False) -> bool:
                hdr_token = (self.headers.get("X-App-Token") or "").strip()
                if secrets.compare_digest(hdr_token, server_ref.api_token):
                    return True
                if allow_query:
                    parsed = urllib.parse.urlparse(self.path)
                    q = urllib.parse.parse_qs(parsed.query)
                    q_tok = (q.get("token") or [""])[0].strip()
                    if secrets.compare_digest(q_tok, server_ref.api_token):
                        return True
                return False

            def do_GET(self) -> None:
                parsed = urllib.parse.urlparse(self.path)
                path = parsed.path

                if path in ("/", "/index.html"):
                    index_file = server_ref.web_dir / "index.html"
                    if not index_file.is_file():
                        self._send_json(HTTPStatus.NOT_FOUND, {"error": "UI index.html not found"})
                        return
                    html = index_file.read_text(encoding="utf-8")
                    html = html.replace("__APP_TOKEN__", server_ref.api_token)
                    self._send_bytes(HTTPStatus.OK, "text/html; charset=utf-8", html.encode("utf-8"))
                    return

                if path.startswith("/static/"):
                    rel = urllib.parse.unquote(path[len("/static/") :]).lstrip("/")
                    candidate = (server_ref.web_dir / rel).resolve()
                    try:
                        candidate.relative_to(server_ref.web_dir)
                    except ValueError:
                        self._send_json(HTTPStatus.FORBIDDEN, {"error": "Forbidden"})
                        return
                    if not candidate.is_file():
                        self._send_json(HTTPStatus.NOT_FOUND, {"error": "Not found"})
                        return
                    ctype, _ = mimetypes.guess_type(str(candidate))
                    self._send_bytes(
                        HTTPStatus.OK,
                        ctype or "application/octet-stream",
                        candidate.read_bytes(),
                    )
                    return

                if path == "/api/state":
                    self._send_json(HTTPStatus.OK, server_ref.get_state())
                    return

                if path == "/api/luau":
                    if not server_ref.luau_path.is_file():
                        self._send_json(HTTPStatus.NOT_FOUND, {"error": "auto_reconnect.lua not found"})
                        return
                    self._send_json(
                        HTTPStatus.OK,
                        {"ok": True, "content": server_ref.luau_path.read_text(encoding="utf-8")},
                    )
                    return

                if path == "/api/config/export":
                    with server_ref._store_lock:
                        export_cfg = dict(server_ref.config)
                    self._send_json(HTTPStatus.OK, {"ok": True, "version": 2, "config": export_cfg})
                    return

                self._send_json(HTTPStatus.NOT_FOUND, {"error": "Not found"})

            def do_POST(self) -> None:
                self._handle_mutation("POST")

            def do_PUT(self) -> None:
                self._handle_mutation("PUT")

            def do_DELETE(self) -> None:
                self._handle_mutation("DELETE")

            def _handle_mutation(self, method: str) -> None:
                parsed = urllib.parse.urlparse(self.path)
                path = parsed.path

                try:
                    body = self._read_json() if method in ("POST", "PUT") else {}
                except (ValueError, json.JSONDecodeError) as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                    return

                allow_query_tok = path == "/api/window-closing"
                if not self._verify_token(allow_query=allow_query_tok):
                    self._send_json(HTTPStatus.FORBIDDEN, {"error": "Forbidden: invalid X-App-Token"})
                    return

                try:
                    status, resp = server_ref._dispatch_mutation(method, path, body)
                except ValueError as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                    return
                except RobloxAuthError as exc:
                    self._send_json(HTTPStatus.UNAUTHORIZED, {"error": str(exc)})
                    return
                except RobloxTransientError as exc:
                    self._send_json(HTTPStatus.BAD_GATEWAY, {"error": str(exc)})
                    return
                except Exception as exc:
                    self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                    return

                self._send_json(status, resp)

        self._httpd = ThreadingHTTPServer((self.host, self.port), _Handler)
        self.port = int(self._httpd.server_address[1])
        self._thread = threading.Thread(target=self._httpd.serve_forever, name="WatchdogWebServer", daemon=True)
        self._thread.start()
        return self.url

    def stop(self) -> None:
        if self.single_ctrl.running:
            self.single_ctrl.stop()
        if self.multi_ctrl.running:
            self.multi_ctrl.stop()
        self.multi_guard.release()
        if self._httpd is not None:
            try:
                self._httpd.shutdown()
                self._httpd.server_close()
            except Exception:
                pass
            self._httpd = None

    def start_watchdog(self) -> dict[str, Any]:
        ctrl = self.active_controller()
        if not ctrl.running:
            ctrl.start()
        return self.get_state()

    def stop_watchdog(self) -> dict[str, Any]:
        if self.single_ctrl.running:
            self.single_ctrl.stop()
        if self.multi_ctrl.running:
            self.multi_ctrl.stop()
        return self.get_state()

    def get_state(self) -> dict[str, Any]:
        with self._store_lock:
            accounts_copy = list(self.accounts)
            cfg_copy = dict(self.config)

        with self._avatar_lock:
            avatars = dict(self._avatars)

        with self._logs_lock:
            logs_copy = list(self._logs)

        exe_path = find_roblox_player_exe()
        version_name = get_roblox_version_name(exe_path) or "unknown"
        monitors = list_monitors()
        presets = cfg_copy.get("game_presets") or []
        preset_by_id = {p["preset_id"]: p for p in presets if isinstance(p, dict) and p.get("preset_id")}
        preset_by_pid = {p["place_id"]: p for p in presets if isinstance(p, dict) and p.get("place_id")}
        needs_setup = (not bool(cfg_copy.get("setup_completed", False))) and len(accounts_copy) == 0

        if accounts_copy:
            snap = self.multi_ctrl.inspect_snapshot()
            snap_by_id = {a.account_id: a for a in snap.accounts}
            enriched_accounts: list[dict[str, Any]] = []
            for prof in accounts_copy:
                s = snap_by_id.get(prof.account_id)
                preset = preset_by_id.get(prof.game_preset_id)
                effective_pid = (
                    (s.place_id if s else "")
                    or prof.place_id
                    or (preset.get("place_id") if preset else "")
                    or str(cfg_copy.get("place_id") or "")
                )
                matched_preset = preset or preset_by_pid.get(effective_pid)
                game_name = (matched_preset.get("name") if matched_preset else "") or f"Place {effective_pid}"
                enriched_accounts.append(
                    {
                        "account_id": prof.account_id,
                        "alias": prof.alias,
                        "username": prof.username,
                        "display_name": prof.display_name,
                        "label": prof.label,
                        "user_id": prof.user_id,
                        "enabled": prof.enabled,
                        "place_id_override": prof.place_id,
                        "private_server_override": prof.private_server_url,
                        "game_preset_id": prof.game_preset_id,
                        "game_name": game_name,
                        "join_mode": prof.join_mode,
                        "job_id": prof.job_id,
                        "disconnect_grace_sec": prof.disconnect_grace_sec,
                        "teleport_grace_sec": prof.teleport_grace_sec,
                        "relaunch_cooldown_sec": prof.relaunch_cooldown_sec,
                        "join_timeout_sec": prof.join_timeout_sec,
                        "max_retries": prof.max_retries,
                        "periodic_restart_min": prof.periodic_restart_min,
                        "group_tag": prof.group_tag,
                        "last_used_at": prof.last_used_at,
                        "avatar_url": avatars.get(prof.user_id, ""),
                        "status": s.status if s else ("DISABLED" if not prof.enabled else "STOPPED"),
                        "pid": s.pid if s else None,
                        "window_visible": s.window_visible if s else False,
                        "log_file": s.log_file if s else "",
                        "place_id": effective_pid,
                        "rejoin_count": s.rejoin_count if s else 0,
                        "last_event": s.last_event if s else "Ready",
                        "launch_uri": s.launch_uri if s else "",
                    }
                )
            return {
                "mode": "multi",
                "running": snap.running,
                "overall_status": snap.overall_status,
                "is_admin": snap.is_admin,
                "multi_lock_status": snap.multi_lock_status,
                "multi_lock_detail": snap.multi_lock_detail,
                "roblox_version": version_name,
                "player_exe": str(exe_path) if exe_path else snap.player_exe,
                "all_pids": snap.all_pids,
                "visible_pids": snap.visible_pids,
                "monitors": monitors,
                "needs_setup": needs_setup,
                "config": cfg_copy,
                "single": None,
                "accounts": enriched_accounts,
                "logs": logs_copy,
                "luau_available": self.luau_path.is_file(),
            }

        snap_s = self.single_ctrl.inspect_snapshot()
        return {
            "mode": "single",
            "running": self.single_ctrl.running,
            "overall_status": snap_s.status,
            "is_admin": snap_s.is_admin,
            "multi_lock_status": self.multi_guard.status,
            "multi_lock_detail": self.multi_guard.detail,
            "roblox_version": version_name,
            "player_exe": str(exe_path) if exe_path else snap_s.player_exe,
            "all_pids": snap_s.pids,
            "visible_pids": snap_s.visible_pids,
            "monitors": monitors,
            "needs_setup": needs_setup,
            "config": cfg_copy,
            "single": dataclasses.asdict(snap_s),
            "accounts": [],
            "logs": logs_copy,
            "luau_available": self.luau_path.is_file(),
        }

    def _sync_accounts_after_change(self, *, was_multi: bool) -> None:
        with self._store_lock:
            snapshot = list(self.accounts)
        now_multi = len(snapshot) > 0
        if was_multi != now_multi:
            if self.single_ctrl.running:
                self.single_ctrl.stop()
            if self.multi_ctrl.running:
                self.multi_ctrl.stop()
            self.append_log(
                "Switched to Multi-Account mode." if now_multi else "Switched to Single-Account mode."
            )
        with self._file_lock:
            self.store.save(snapshot)
        self.multi_ctrl.set_accounts(snapshot)

    def _dispatch_mutation(self, method: str, path: str, body: dict[str, Any]) -> tuple[int, dict[str, Any]]:
        if path == "/api/heartbeat" and method == "POST":
            self.last_heartbeat_at = time.monotonic()
            return HTTPStatus.OK, {"ok": True}

        if path == "/api/window-closing" and method == "POST":
            self.window_closed_event.set()
            return HTTPStatus.OK, {"ok": True}

        if path == "/api/refresh" and method == "POST":
            if self._fetch_avatars_enabled:
                threading.Thread(target=self.refresh_avatars, daemon=True).start()
            return HTTPStatus.OK, self.get_state()

        if path == "/api/multi-lock" and method == "POST":
            action = str(body.get("action") or "").strip().lower()
            if action == "unlock":
                status, detail = self.multi_ctrl.close_all_and_unlock_multi()
                return HTTPStatus.OK, {"ok": True, "status": status, "detail": detail, "state": self.get_state()}
            enabled = bool(body.get("enabled", True))
            with self._store_lock:
                self.config["enable_multi_instance"] = enabled
                saved = save_config(self.config_path, self.config)
                self.config = saved
            self.single_ctrl.update_config(saved)
            self.multi_ctrl.update_config(saved)
            if enabled:
                st, det = self.multi_guard.acquire()
            else:
                self.multi_guard.release()
                st, det = self.multi_guard.status, self.multi_guard.detail
            self.append_log(f"Multi-Instance lock -> {st}: {det}")
            return HTTPStatus.OK, {"ok": True, "status": st, "detail": det, "state": self.get_state()}

        if path == "/api/watchdog/start" and method == "POST":
            return HTTPStatus.OK, {"ok": True, "state": self.start_watchdog()}

        if path == "/api/watchdog/stop" and method == "POST":
            return HTTPStatus.OK, {"ok": True, "state": self.stop_watchdog()}

        if path == "/api/watchdog/rejoin-all" and method == "POST":
            if self.is_multi_mode:
                threading.Thread(
                    target=lambda: self.multi_ctrl.rejoin_all("Manual Rejoin All", stagger=True),
                    daemon=True,
                ).start()
            else:
                threading.Thread(
                    target=lambda: self.single_ctrl.rejoin_now("Manual Rejoin"),
                    daemon=True,
                ).start()
            return HTTPStatus.ACCEPTED, {"ok": True, "queued": True}

        if path == "/api/settings" and method == "POST":
            pid = str(body.get("place_id") or self.config.get("place_id") or DEFAULT_PLACE_ID).strip()
            ps = str(body.get("private_server_url") if "private_server_url" in body else self.config.get("private_server_url", "")).strip()
            build_launch_uri(pid, ps)
            disc = _parse_positive_int(body.get("disconnect_grace_sec", self.config["disconnect_grace_sec"]), "Disconnect Grace")
            tp = _parse_positive_int(body.get("teleport_grace_sec", self.config["teleport_grace_sec"]), "Teleport Grace")
            cd = _parse_positive_int(body.get("relaunch_cooldown_sec", self.config["relaunch_cooldown_sec"]), "Relaunch Cooldown")
            stag = _parse_positive_int(body.get("launch_stagger_sec", self.config.get("launch_stagger_sec", 8)), "Launch Stagger", allow_zero=True)
            win_w = _parse_positive_int(body.get("window_width", self.config.get("window_width", 800)), "Window Width")
            win_h = _parse_positive_int(body.get("window_height", self.config.get("window_height", 600)), "Window Height")
            win_mon = _nonneg_int(body.get("window_monitor", self.config.get("window_monitor", 0)))

            lang = str(body.get("language") or self.config.get("language") or "th")
            if lang not in ("th", "en"):
                lang = "th"
            density = str(body.get("view_density") or self.config.get("view_density") or "card")
            if density not in ("card", "compact", "list"):
                density = "card"
            theme = str(body.get("accent_theme") or self.config.get("accent_theme") or "emerald")
            if theme not in ("emerald", "violet", "sky", "amber", "mono"):
                theme = "emerald"
            layout_mode = str(body.get("window_layout_mode") or self.config.get("window_layout_mode") or "grid")
            if layout_mode not in ("grid", "custom_size"):
                layout_mode = "grid"
            webhook = str(body.get("discord_webhook_url") if "discord_webhook_url" in body else self.config.get("discord_webhook_url", "")).strip()
            presets = normalize_game_presets(body["game_presets"]) if "game_presets" in body else self.config.get("game_presets")

            with self._store_lock:
                new_cfg = {
                    **self.config,
                    "place_id": pid,
                    "private_server_url": ps,
                    "disconnect_grace_sec": disc,
                    "teleport_grace_sec": tp,
                    "relaunch_cooldown_sec": cd,
                    "launch_stagger_sec": stag,
                    "require_internet": bool(body.get("require_internet", self.config["require_internet"])),
                    "auto_start_watchdog": bool(body.get("auto_start_watchdog", self.config["auto_start_watchdog"])),
                    "enable_multi_instance": bool(body.get("enable_multi_instance", self.config.get("enable_multi_instance", True))),
                    "auto_tile_windows": bool(body.get("auto_tile_windows", self.config.get("auto_tile_windows", False))),
                    "setup_completed": bool(body.get("setup_completed", self.config.get("setup_completed", False))),
                    "language": lang,
                    "view_density": density,
                    "accent_theme": theme,
                    "window_layout_mode": layout_mode,
                    "window_width": max(320, win_w),
                    "window_height": max(240, win_h),
                    "window_monitor": win_mon,
                    "discord_webhook_url": webhook,
                    "game_presets": presets,
                }
                saved = save_config(self.config_path, new_cfg)
                self.config = saved

            self.single_ctrl.update_config(saved)
            self.multi_ctrl.update_config(saved)
            if saved.get("enable_multi_instance", True):
                self.multi_guard.acquire()
            else:
                self.multi_guard.release()
            self.append_log(f"Settings saved -> PlaceId={saved['place_id']} ({saved['language']}/{saved['accent_theme']})")
            return HTTPStatus.OK, {"ok": True, "state": self.get_state()}

        if path == "/api/games/lookup" and method == "POST":
            raw_in = str(body.get("input") or "").strip()
            if not raw_in:
                raise ValueError("กรุณาระบุ Place ID หรือลิงก์เกม Roblox")
            pid, ps_url = parse_target_override(raw_in, str(self.config.get("place_id") or DEFAULT_PLACE_ID))
            info = self.auth_client.fetch_game_info(pid)
            return HTTPStatus.OK, {"ok": True, "game": {**info, "private_server_url": ps_url}}

        if path == "/api/games/presets" and method == "POST":
            pid = str(body.get("place_id") or "").strip()
            if not pid.isdigit():
                raise ValueError("Place ID ต้องเป็นตัวเลขเท่านั้น")
            ps = str(body.get("private_server_url") or "").strip()
            if ps:
                build_launch_uri(pid, ps)
            name = str(body.get("name") or f"Place {pid}").strip()
            uni = str(body.get("universe_id") or "").strip()
            icon = str(body.get("icon_url") or "").strip()
            set_default = bool(body.get("set_default", False))
            preset_id = str(body.get("preset_id") or f"preset_{pid}_{uuid.uuid4().hex[:6]}").strip()

            with self._store_lock:
                presets = list(self.config.get("game_presets") or [])
                existing = next((p for p in presets if isinstance(p, dict) and p.get("place_id") == pid), None)
                if existing is not None:
                    existing["name"] = name
                    if uni:
                        existing["universe_id"] = uni
                    if icon:
                        existing["icon_url"] = icon
                    existing["private_server_url"] = ps
                    preset_out = dict(existing)
                else:
                    preset_out = {
                        "preset_id": preset_id,
                        "name": name,
                        "place_id": pid,
                        "universe_id": uni,
                        "icon_url": icon,
                        "private_server_url": ps,
                    }
                    presets.append(preset_out)
                new_cfg = {**self.config, "game_presets": presets}
                if set_default:
                    new_cfg["place_id"] = pid
                    new_cfg["game_name"] = name
                    new_cfg["universe_id"] = uni or new_cfg.get("universe_id", "")
                    new_cfg["private_server_url"] = ps
                saved = save_config(self.config_path, new_cfg)
                self.config = saved
            self.single_ctrl.update_config(saved)
            self.multi_ctrl.update_config(saved)
            self.append_log(f"Saved game preset: {name} ({pid})")
            return HTTPStatus.OK, {"ok": True, "preset": preset_out, "state": self.get_state()}

        if path.startswith("/api/games/presets/") and method == "DELETE":
            target_pid_id = path.split("/", 4)[4] if len(path.split("/")) >= 5 else ""
            with self._store_lock:
                presets = [p for p in (self.config.get("game_presets") or []) if p.get("preset_id") != target_pid_id]
                if not presets:
                    raise ValueError("ต้องมีเกมอย่างน้อย 1 รายการในคลัง")
                saved = save_config(self.config_path, {**self.config, "game_presets": presets})
                self.config = saved
            self.single_ctrl.update_config(saved)
            self.multi_ctrl.update_config(saved)
            return HTTPStatus.OK, {"ok": True, "state": self.get_state()}

        if path == "/api/wizard/complete" and method == "POST":
            pid = str(body.get("place_id") or self.config.get("place_id") or DEFAULT_PLACE_ID).strip()
            ps = str(body.get("private_server_url") or "").strip()
            if not pid.isdigit():
                raise ValueError("Place ID ต้องเป็นตัวเลขเท่านั้น")
            if ps:
                build_launch_uri(pid, ps)
            game_name = str(body.get("game_name") or self.config.get("game_name") or f"Place {pid}").strip()
            uni = str(body.get("universe_id") or "").strip()
            icon = str(body.get("icon_url") or "").strip()
            lang = str(body.get("language") or self.config.get("language") or "th")
            density = str(body.get("view_density") or self.config.get("view_density") or "card")
            theme = str(body.get("accent_theme") or self.config.get("accent_theme") or "emerald")
            multi_en = bool(body.get("enable_multi_instance", True))

            with self._store_lock:
                presets = list(self.config.get("game_presets") or [])
                existing = next((p for p in presets if isinstance(p, dict) and p.get("place_id") == pid), None)
                if existing is not None:
                    existing["name"] = game_name
                    existing["private_server_url"] = ps
                    if uni:
                        existing["universe_id"] = uni
                    if icon:
                        existing["icon_url"] = icon
                else:
                    presets.insert(
                        0,
                        {
                            "preset_id": f"preset_{pid}",
                            "name": game_name,
                            "place_id": pid,
                            "universe_id": uni,
                            "icon_url": icon,
                            "private_server_url": ps,
                        },
                    )
                saved = save_config(
                    self.config_path,
                    {
                        **self.config,
                        "place_id": pid,
                        "game_name": game_name,
                        "universe_id": uni or self.config.get("universe_id", ""),
                        "private_server_url": ps,
                        "language": lang,
                        "view_density": density,
                        "accent_theme": theme,
                        "enable_multi_instance": multi_en,
                        "setup_completed": True,
                        "game_presets": presets,
                    },
                )
                self.config = saved
            self.single_ctrl.update_config(saved)
            self.multi_ctrl.update_config(saved)
            if multi_en:
                self.multi_guard.acquire()
            else:
                self.multi_guard.release()
            self.append_log(f"Initial setup completed -> {game_name} ({pid})")
            return HTTPStatus.OK, {"ok": True, "state": self.get_state()}

        if path == "/api/webhook/test" and method == "POST":
            url = str(body.get("webhook_url") or self.config.get("discord_webhook_url") or "").strip()
            ok, err = send_discord_webhook(
                url,
                "Rainblox Watchdog Connected",
                "Test alert from Rainblox v2 — Discord notifications are active.",
                color=0x22C55E,
            )
            if not ok:
                raise ValueError(err or "Failed to send Discord test webhook")
            self.append_log("Sent test Discord webhook notification.")
            return HTTPStatus.OK, {"ok": True}

        if path == "/api/config/import" and method == "POST":
            raw_cfg = body.get("config") if isinstance(body.get("config"), dict) else body
            if not isinstance(raw_cfg, dict):
                raise ValueError("Invalid config payload")
            pid = str(raw_cfg.get("place_id") or self.config.get("place_id") or DEFAULT_PLACE_ID).strip()
            ps = str(raw_cfg.get("private_server_url") or "").strip()
            build_launch_uri(pid, ps)
            with self._store_lock:
                merged = {**self.config, **raw_cfg, "place_id": pid, "private_server_url": ps}
                saved = save_config(self.config_path, merged)
                self.config = saved
            self.single_ctrl.update_config(saved)
            self.multi_ctrl.update_config(saved)
            self.append_log("Imported configuration bundle (without cookies).")
            return HTTPStatus.OK, {"ok": True, "state": self.get_state()}

        if path == "/api/tile-windows" and method == "POST":
            count = self.multi_ctrl.tile_windows()
            return HTTPStatus.OK, {"ok": True, "tiled": count}

        if path == "/api/logs/clear" and method == "POST":
            with self._logs_lock:
                self._logs.clear()
            return HTTPStatus.OK, {"ok": True}

        if path == "/api/run-as-admin" and method == "POST":
            if os.name != "nt":
                return HTTPStatus.BAD_REQUEST, {"error": "Admin elevation is Windows-only"}
            py_exe = Path(sys.executable)
            pyw_exe = py_exe.with_name("pythonw.exe")
            target_exe = str(pyw_exe if pyw_exe.exists() else py_exe)
            app_entry = BASE_DIR / "app.py"
            params = f'"{app_entry}" --autostart'
            ret = int(ctypes.windll.shell32.ShellExecuteW(None, "runas", target_exe, params, str(BASE_DIR), 1))
            if ret > 32:
                self.restart_requested = True
                self.window_closed_event.set()
                return HTTPStatus.OK, {"ok": True, "relaunching": True}
            return HTTPStatus.BAD_REQUEST, {"error": f"UAC elevation cancelled or failed (code {ret})"}

        if path == "/api/accounts" and method == "POST":
            clean = normalize_cookie(str(body.get("cookie") or ""))
            if not clean:
                raise ValueError("กรุณาวาง .ROBLOSECURITY Cookie")
            alias = str(body.get("alias") or "").strip()
            place_ov = str(body.get("place_id") or "").strip()
            ps_ov = str(body.get("private_server_url") or "").strip()
            enabled = bool(body.get("enabled", True))
            preset_id = str(body.get("game_preset_id") or "").strip()
            jm = str(body.get("join_mode") or "auto").strip().lower()
            if jm not in ("auto", "public", "private", "job"):
                jm = "auto"
            job_id = str(body.get("job_id") or "").strip()
            group_tag = str(body.get("group_tag") or "").strip()
            if place_ov and not place_ov.isdigit():
                raise ValueError("Place ID Override ต้องเป็นตัวเลขเท่านั้น")
            if ps_ov:
                build_launch_uri(place_ov or str(self.config.get("place_id") or DEFAULT_PLACE_ID), ps_ov)

            user_info = self.auth_client.fetch_authenticated_user(clean)
            enc = self.store.encrypt_cookie(clean)

            with self._store_lock:
                was_multi = len(self.accounts) > 0
                existing = next((a for a in self.accounts if a.user_id == user_info["id"]), None)
                if existing is not None:
                    existing.encrypted_cookie = enc
                    existing.username = user_info["name"]
                    existing.display_name = user_info["displayName"]
                    if alias:
                        existing.alias = alias
                    if place_ov:
                        existing.place_id = place_ov
                    if ps_ov:
                        existing.private_server_url = ps_ov
                    if preset_id:
                        existing.game_preset_id = preset_id
                    if "join_mode" in body:
                        existing.join_mode = jm
                    if "job_id" in body:
                        existing.job_id = job_id
                    if "group_tag" in body:
                        existing.group_tag = group_tag
                    existing.enabled = enabled
                    saved_acc = existing
                    self.append_log(f"Updated account {saved_acc.label} (ID {saved_acc.user_id}).")
                else:
                    saved_acc = AccountProfile(
                        account_id=AccountProfile.new_id(),
                        alias=alias,
                        username=user_info["name"],
                        display_name=user_info["displayName"],
                        user_id=user_info["id"],
                        enabled=enabled,
                        place_id=place_ov,
                        private_server_url=ps_ov,
                        encrypted_cookie=enc,
                        game_preset_id=preset_id,
                        join_mode=jm,
                        job_id=job_id,
                        disconnect_grace_sec=_opt_pos_int(body.get("disconnect_grace_sec")),
                        teleport_grace_sec=_opt_pos_int(body.get("teleport_grace_sec")),
                        relaunch_cooldown_sec=_opt_pos_int(body.get("relaunch_cooldown_sec")),
                        join_timeout_sec=_opt_pos_int(body.get("join_timeout_sec")),
                        max_retries=_nonneg_int(body.get("max_retries")),
                        periodic_restart_min=_nonneg_int(body.get("periodic_restart_min")),
                        group_tag=group_tag,
                    )
                    self.accounts.append(saved_acc)
                    self.append_log(f"Added account {saved_acc.label} (ID {saved_acc.user_id}).")
            self._sync_accounts_after_change(was_multi=was_multi)

            if self._fetch_avatars_enabled:
                threading.Thread(target=self.refresh_avatars, daemon=True).start()
            return HTTPStatus.OK, {"ok": True, "account_id": saved_acc.account_id, "state": self.get_state()}

        if path == "/api/accounts/bulk-enabled" and method == "POST":
            enabled = bool(body.get("enabled", True))
            kill_if_running = bool(body.get("kill_if_running", not enabled))
            with self._store_lock:
                for acc in self.accounts:
                    acc.enabled = enabled
                acc_ids = [a.account_id for a in self.accounts]
            self._sync_accounts_after_change(was_multi=len(acc_ids) > 0)
            if not enabled and kill_if_running:
                for aid in acc_ids:
                    self.multi_ctrl.kill_account(aid, disable=True)
            self.append_log(
                f"Bulk action: {'enabled all accounts' if enabled else 'moved all accounts to Inactive'}."
            )
            return HTTPStatus.OK, {"ok": True, "state": self.get_state()}

        if path == "/api/accounts/launch-selected" and method == "POST":
            raw_ids = body.get("account_ids")
            if not isinstance(raw_ids, list) or not raw_ids:
                raise ValueError("กรุณาเลือกอย่างน้อย 1 บัญชี")
            account_ids = [str(x).strip() for x in raw_ids if str(x).strip()]
            raw_target = str(body.get("target_override") or "").strip()
            pid_ov = ""
            ps_ov = ""
            if raw_target:
                pid_ov, ps_ov = parse_target_override(raw_target, str(self.config.get("place_id") or DEFAULT_PLACE_ID))
            id_set = set(account_ids)
            with self._store_lock:
                for acc in self.accounts:
                    if acc.account_id in id_set:
                        acc.enabled = True
            self._sync_accounts_after_change(was_multi=True)
            threading.Thread(
                target=lambda: self.multi_ctrl.launch_selected(
                    account_ids,
                    place_id_override=pid_ov,
                    private_server_override=ps_ov,
                    reason="Queued Launch",
                    stagger=True,
                ),
                daemon=True,
            ).start()
            return HTTPStatus.ACCEPTED, {"ok": True, "queued": len(account_ids), "state": self.get_state()}

        if path.startswith("/api/accounts/"):
            parts = path.split("/")
            # /api/accounts/<id> -> ['', 'api', 'accounts', '<id>']
            # /api/accounts/<id>/launch -> ['', 'api', 'accounts', '<id>', 'launch']
            if len(parts) == 4:
                acc_id = parts[3]
                if method == "PUT":
                    place_ov = str(body.get("place_id") or "").strip() if "place_id" in body else None
                    ps_ov = str(body.get("private_server_url") or "").strip() if "private_server_url" in body else None
                    if place_ov is not None and place_ov and not place_ov.isdigit():
                        raise ValueError("Place ID Override ต้องเป็นตัวเลขเท่านั้น")
                    if ps_ov:
                        build_launch_uri(place_ov or str(self.config.get("place_id") or DEFAULT_PLACE_ID), ps_ov)

                    new_cookie = normalize_cookie(str(body.get("cookie") or ""))
                    user_info = self.auth_client.fetch_authenticated_user(new_cookie) if new_cookie else None
                    enc = self.store.encrypt_cookie(new_cookie) if new_cookie else None
                    kill_if_running = bool(body.get("kill_if_running", False))

                    with self._store_lock:
                        acc = next((a for a in self.accounts if a.account_id == acc_id), None)
                        if acc is None:
                            return HTTPStatus.NOT_FOUND, {"error": "Account not found"}
                        if "alias" in body:
                            acc.alias = str(body.get("alias") or "").strip()
                        if "game_preset_id" in body:
                            acc.game_preset_id = str(body.get("game_preset_id") or "").strip()
                            if "place_id" not in body:
                                acc.place_id = ""
                        if place_ov is not None:
                            acc.place_id = place_ov
                        if ps_ov is not None:
                            acc.private_server_url = ps_ov
                        if "join_mode" in body:
                            jm = str(body.get("join_mode") or "auto").strip().lower()
                            acc.join_mode = jm if jm in ("auto", "public", "private", "job") else "auto"
                        if "job_id" in body:
                            acc.job_id = str(body.get("job_id") or "").strip()
                        if "disconnect_grace_sec" in body:
                            acc.disconnect_grace_sec = _opt_pos_int(body.get("disconnect_grace_sec"))
                        if "teleport_grace_sec" in body:
                            acc.teleport_grace_sec = _opt_pos_int(body.get("teleport_grace_sec"))
                        if "relaunch_cooldown_sec" in body:
                            acc.relaunch_cooldown_sec = _opt_pos_int(body.get("relaunch_cooldown_sec"))
                        if "join_timeout_sec" in body:
                            acc.join_timeout_sec = _opt_pos_int(body.get("join_timeout_sec"))
                        if "max_retries" in body:
                            acc.max_retries = _nonneg_int(body.get("max_retries"))
                        if "periodic_restart_min" in body:
                            acc.periodic_restart_min = _nonneg_int(body.get("periodic_restart_min"))
                        if "group_tag" in body:
                            acc.group_tag = str(body.get("group_tag") or "").strip()
                        if "enabled" in body:
                            acc.enabled = bool(body.get("enabled"))
                        if enc is not None and user_info is not None:
                            acc.encrypted_cookie = enc
                            acc.username = user_info["name"]
                            acc.display_name = user_info["displayName"]
                            acc.user_id = user_info["id"]
                        is_enabled_now = acc.enabled
                        acc_label = acc.label
                    self._sync_accounts_after_change(was_multi=True)
                    if not is_enabled_now and kill_if_running:
                        self.multi_ctrl.kill_account(acc_id, disable=True)
                    self.append_log(f"Updated account {acc_label}.")
                    return HTTPStatus.OK, {"ok": True, "state": self.get_state()}

                if method == "DELETE":
                    with self._store_lock:
                        acc = next((a for a in self.accounts if a.account_id == acc_id), None)
                        if acc is None:
                            return HTTPStatus.NOT_FOUND, {"error": "Account not found"}
                        self.accounts = [a for a in self.accounts if a.account_id != acc_id]
                    self._sync_accounts_after_change(was_multi=True)
                    self.append_log(f"Removed account {acc.label}.")
                    return HTTPStatus.OK, {"ok": True, "state": self.get_state()}

            if len(parts) == 5 and method == "POST":
                acc_id, action = parts[3], parts[4]
                if action == "launch":
                    raw_target = str(body.get("target_override") or "").strip()
                    pid_ov = ""
                    ps_ov = ""
                    if raw_target:
                        pid_ov, ps_ov = parse_target_override(
                            raw_target, str(self.config.get("place_id") or DEFAULT_PLACE_ID)
                        )
                    with self._store_lock:
                        acc = next((a for a in self.accounts if a.account_id == acc_id), None)
                        if acc is None:
                            return HTTPStatus.NOT_FOUND, {"error": "Account not found"}
                        acc.enabled = True
                    self._sync_accounts_after_change(was_multi=True)
                    threading.Thread(
                        target=lambda: self.multi_ctrl.rejoin_account(
                            acc_id,
                            "Manual Launch",
                            place_id_override=pid_ov,
                            private_server_override=ps_ov,
                        ),
                        daemon=True,
                    ).start()
                    return HTTPStatus.ACCEPTED, {"ok": True, "queued": True, "state": self.get_state()}

                if action == "kill":
                    with self._store_lock:
                        acc = next((a for a in self.accounts if a.account_id == acc_id), None)
                        if acc is None:
                            return HTTPStatus.NOT_FOUND, {"error": "Account not found"}
                        acc.enabled = False
                    self._sync_accounts_after_change(was_multi=True)
                    self.multi_ctrl.kill_account(acc_id, disable=True)
                    return HTTPStatus.OK, {"ok": True, "state": self.get_state()}

        if path == "/api/quick-login/start" and method == "POST":
            sess = self.auth_client.create_quick_login()
            sid = uuid.uuid4().hex
            with self._ql_lock:
                self._ql_sessions[sid] = sess
            return HTTPStatus.OK, {
                "ok": True,
                "session_id": sid,
                "code": sess.code,
                "expiration_time": sess.expiration_time,
                "confirm_url": QUICK_LOGIN_CONFIRM_URL,
            }

        if path == "/api/quick-login/poll" and method == "POST":
            sid = str(body.get("session_id") or "").strip()
            with self._ql_lock:
                sess = self._ql_sessions.get(sid)
            if sess is None:
                return HTTPStatus.NOT_FOUND, {"error": "Quick Login session not found or expired"}

            res = self.auth_client.poll_quick_login_status(sess.code, sess.private_key)
            st = res.get("status", "")
            if st == "Validated":
                raw_cookie, user_info = self.auth_client.exchange_quick_login(sess.code, sess.private_key)
                enc = self.store.encrypt_cookie(raw_cookie)
                with self._ql_lock:
                    self._ql_sessions.pop(sid, None)

                alias = str(body.get("alias") or "").strip()
                place_ov = str(body.get("place_id") or "").strip()
                ps_ov = str(body.get("private_server_url") or "").strip()
                existing_id = str(body.get("existing_account_id") or "").strip()
                if place_ov and not place_ov.isdigit():
                    place_ov = ""
                if ps_ov:
                    try:
                        build_launch_uri(place_ov or str(self.config.get("place_id") or DEFAULT_PLACE_ID), ps_ov)
                    except ValueError:
                        ps_ov = ""

                with self._store_lock:
                    was_multi = len(self.accounts) > 0
                    target = None
                    if existing_id:
                        target = next((a for a in self.accounts if a.account_id == existing_id), None)
                    if target is None:
                        target = next((a for a in self.accounts if a.user_id == user_info["id"]), None)
                    if target is not None:
                        target.encrypted_cookie = enc
                        target.username = user_info["name"]
                        target.display_name = user_info["displayName"]
                        target.user_id = user_info["id"]
                        if alias:
                            target.alias = alias
                        if existing_id or place_ov:
                            target.place_id = place_ov
                        if existing_id or ps_ov:
                            target.private_server_url = ps_ov
                        target.enabled = True
                        self.append_log(f"Quick Login updated {target.label} (ID {target.user_id}).")
                    else:
                        target = AccountProfile(
                            account_id=AccountProfile.new_id(),
                            alias=alias,
                            username=user_info["name"],
                            display_name=user_info["displayName"],
                            user_id=user_info["id"],
                            enabled=True,
                            place_id=place_ov,
                            private_server_url=ps_ov,
                            encrypted_cookie=enc,
                        )
                        self.accounts.append(target)
                        self.append_log(f"Quick Login added {target.label} (ID {target.user_id}).")
                self._sync_accounts_after_change(was_multi=was_multi)

                if self._fetch_avatars_enabled:
                    threading.Thread(target=self.refresh_avatars, daemon=True).start()
                return HTTPStatus.OK, {
                    "ok": True,
                    "status": "Saved",
                    "username": user_info["name"],
                    "user_id": user_info["id"],
                    "state": self.get_state(),
                }

            if st in ("Cancelled", "CodeInvalid", "Expired"):
                with self._ql_lock:
                    self._ql_sessions.pop(sid, None)
            return HTTPStatus.OK, {
                "ok": True,
                "status": st,
                "account_name": res.get("accountName", ""),
            }

        if path == "/api/quick-login/cancel" and method == "POST":
            sid = str(body.get("session_id") or "").strip()
            with self._ql_lock:
                sess = self._ql_sessions.pop(sid, None)
            if sess is not None:
                self.auth_client.cancel_quick_login(sess.code, sess.private_key)
            return HTTPStatus.OK, {"ok": True}

        return HTTPStatus.NOT_FOUND, {"error": "Unknown API endpoint"}
