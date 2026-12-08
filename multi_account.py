"""Multi-account helpers: Windows DPAPI cookie storage, singleton guard, Roblox auth tickets, and window tiling."""
from __future__ import annotations

import base64
import ctypes
import json
import math
import os
import random
import re
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Callable
from urllib.parse import parse_qs, urlparse

try:
    from ctypes import wintypes
except ImportError:  # pragma: no cover - non-Windows fallback
    wintypes = None  # type: ignore[assignment]

_RE_RAW_CODE = re.compile(r"^[A-Za-z0-9_-]{8,}$")
_RE_GAMES_URL = re.compile(r"roblox\.com/(?:[a-z]{2}/)?games/(\d+)", re.IGNORECASE)
_RE_GAMEINFO = re.compile(r"gameinfo:[^+]+")

_CRYPTPROTECT_UI_FORBIDDEN = 0x1
_ERROR_ALREADY_EXISTS = 183
_SPI_GETWORKAREA = 0x0030
_SW_RESTORE = 9

USER_AGENT = "Roblox/WinInet"
QUICK_LOGIN_CONFIRM_URL = "https://www.roblox.com/crossdevicelogin/ConfirmCode"
_RE_SET_COOKIE_ROBLO = re.compile(r"\.ROBLOSECURITY=([^;\r\n]+)")


@dataclass
class QuickLoginSession:
    code: str
    private_key: str
    status: str = "Created"
    expiration_time: str = ""
    account_name: str = ""


class RobloxAuthError(RuntimeError):
    """Raised when a Roblox .ROBLOSECURITY cookie is invalid, expired, or rejected."""


class RobloxTransientError(RuntimeError):
    """Raised on temporary network, rate-limit, or server errors when calling Roblox APIs."""


def extract_private_server_code(raw: str) -> str:
    """Extract private server link code from Roblox URL or raw code string."""
    text = (raw or "").strip()
    if not text:
        return ""

    if "://" in text or "roblox.com" in text.lower() or "code=" in text.lower():
        candidate = text if "://" in text else f"https://{text}"
        parsed = urlparse(candidate)
        qs = parse_qs(parsed.query)
        for key in ("privateServerLinkCode", "linkCode", "code"):
            vals = qs.get(key)
            if vals and vals[0].strip():
                return vals[0].strip()

    if _RE_RAW_CODE.match(text):
        return text
    return ""


def normalize_cookie(raw: str) -> str:
    """Normalize pasted .ROBLOSECURITY cookie text into raw cookie value."""
    text = (raw or "").strip()
    if len(text) >= 2 and ((text[0] == '"' and text[-1] == '"') or (text[0] == "'" and text[-1] == "'")):
        text = text[1:-1].strip()
    if text.lower().startswith("cookie:"):
        text = text[7:].strip()
    if text.startswith(".ROBLOSECURITY="):
        text = text[len(".ROBLOSECURITY=") :]
    elif ".ROBLOSECURITY=" in text:
        idx = text.find(".ROBLOSECURITY=")
        text = text[idx + len(".ROBLOSECURITY=") :]
    if ";" in text:
        text = text.split(";", 1)[0]
    text = text.strip()
    if len(text) >= 2 and ((text[0] == '"' and text[-1] == '"') or (text[0] == "'" and text[-1] == "'")):
        text = text[1:-1].strip()
    return text


def redact_launch_uri(uri: str) -> str:
    """Redact one-time authentication ticket from a roblox-player: URI for logs and snapshots."""
    if not uri:
        return ""
    return _RE_GAMEINFO.sub("gameinfo:<REDACTED>", uri)


if os.name == "nt" and wintypes is not None:

    class _DATA_BLOB(ctypes.Structure):
        _fields_ = [
            ("cbData", wintypes.DWORD),
            ("pbData", ctypes.POINTER(ctypes.c_char)),
        ]

    class _RECT(ctypes.Structure):
        _fields_ = [
            ("left", ctypes.c_long),
            ("top", ctypes.c_long),
            ("right", ctypes.c_long),
            ("bottom", ctypes.c_long),
        ]

    class _MONITORINFO(ctypes.Structure):
        _fields_ = [
            ("cbSize", wintypes.DWORD),
            ("rcMonitor", _RECT),
            ("rcWork", _RECT),
            ("dwFlags", wintypes.DWORD),
        ]

    _crypt32 = ctypes.WinDLL("crypt32", use_last_error=True)
    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    _user32 = ctypes.WinDLL("user32", use_last_error=True)

    _crypt32.CryptProtectData.argtypes = [
        ctypes.POINTER(_DATA_BLOB),
        wintypes.LPCWSTR,
        ctypes.POINTER(_DATA_BLOB),
        wintypes.LPVOID,
        wintypes.LPVOID,
        wintypes.DWORD,
        ctypes.POINTER(_DATA_BLOB),
    ]
    _crypt32.CryptProtectData.restype = wintypes.BOOL

    _crypt32.CryptUnprotectData.argtypes = [
        ctypes.POINTER(_DATA_BLOB),
        ctypes.POINTER(wintypes.LPWSTR),
        ctypes.POINTER(_DATA_BLOB),
        wintypes.LPVOID,
        wintypes.LPVOID,
        wintypes.DWORD,
        ctypes.POINTER(_DATA_BLOB),
    ]
    _crypt32.CryptUnprotectData.restype = wintypes.BOOL

    _kernel32.LocalFree.argtypes = [wintypes.HLOCAL]
    _kernel32.LocalFree.restype = wintypes.HLOCAL

    _kernel32.CreateMutexW.argtypes = [wintypes.LPVOID, wintypes.BOOL, wintypes.LPCWSTR]
    _kernel32.CreateMutexW.restype = wintypes.HANDLE

    _kernel32.ReleaseMutex.argtypes = [wintypes.HANDLE]
    _kernel32.ReleaseMutex.restype = wintypes.BOOL

    _kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    _kernel32.CloseHandle.restype = wintypes.BOOL
else:  # pragma: no cover - non-Windows fallback
    _crypt32 = None
    _kernel32 = None
    _user32 = None


def protect_secret(plaintext: str) -> str:
    """Encrypt a UTF-8 secret with Windows DPAPI (current user scope) and return a `dpapi:` token."""
    if os.name != "nt" or _crypt32 is None or _kernel32 is None:
        raise RuntimeError("Windows DPAPI is only available on Windows")
    raw = plaintext.encode("utf-8")
    buf = ctypes.create_string_buffer(raw, len(raw))
    in_blob = _DATA_BLOB(len(raw), ctypes.cast(buf, ctypes.POINTER(ctypes.c_char)))
    out_blob = _DATA_BLOB()
    ok = _crypt32.CryptProtectData(
        ctypes.byref(in_blob),
        "RobloxAutoRejoinCookie",
        None,
        None,
        None,
        _CRYPTPROTECT_UI_FORBIDDEN,
        ctypes.byref(out_blob),
    )
    if not ok:
        err = ctypes.get_last_error()
        raise RuntimeError(f"DPAPI CryptProtectData failed (error {err})")
    try:
        cipher = ctypes.string_at(out_blob.pbData, out_blob.cbData)
    finally:
        if out_blob.pbData:
            _kernel32.LocalFree(out_blob.pbData)
    return "dpapi:" + base64.b64encode(cipher).decode("ascii")


def unprotect_secret(token: str) -> str:
    """Decrypt a `dpapi:` token back into UTF-8 plaintext using Windows DPAPI."""
    if os.name != "nt" or _crypt32 is None or _kernel32 is None:
        raise RuntimeError("Windows DPAPI is only available on Windows")
    if not token.startswith("dpapi:"):
        raise ValueError("Unsupported encrypted secret format (expected 'dpapi:' prefix)")
    cipher = base64.b64decode(token[len("dpapi:") :].encode("ascii"))
    buf = ctypes.create_string_buffer(cipher, len(cipher))
    in_blob = _DATA_BLOB(len(cipher), ctypes.cast(buf, ctypes.POINTER(ctypes.c_char)))
    out_blob = _DATA_BLOB()
    ok = _crypt32.CryptUnprotectData(
        ctypes.byref(in_blob),
        None,
        None,
        None,
        None,
        _CRYPTPROTECT_UI_FORBIDDEN,
        ctypes.byref(out_blob),
    )
    if not ok:
        err = ctypes.get_last_error()
        raise RuntimeError(f"DPAPI CryptUnprotectData failed (error {err})")
    try:
        plain = ctypes.string_at(out_blob.pbData, out_blob.cbData)
    finally:
        if out_blob.pbData:
            _kernel32.LocalFree(out_blob.pbData)
    return plain.decode("utf-8")


class MultiInstanceGuard:
    """Holds the named Roblox singleton mutex so multiple RobloxPlayerBeta windows can run."""

    def __init__(self, mutex_name: str = "ROBLOX_singletonEvent") -> None:
        self.mutex_name = mutex_name
        self._handle: int | None = None
        self._owns_mutex: bool = False
        self.status: str = "DISABLED"
        self.detail: str = "Multi-instance lock not started"

    def acquire(self) -> tuple[str, str]:
        """Acquire or share the Roblox singleton mutex; returns (status, detail)."""
        if self._handle:
            return self.status, self.detail
        if os.name != "nt" or _kernel32 is None:
            self.status = "DISABLED"
            self.detail = "Multi-instance mutex is Windows-only"
            return self.status, self.detail

        ctypes.set_last_error(0)
        handle = _kernel32.CreateMutexW(None, True, self.mutex_name)
        err = ctypes.get_last_error()
        if handle:
            self._handle = int(handle)
            if err == 0:
                self._owns_mutex = True
                self.status = "ACTIVE"
                self.detail = "Multi-instance lock active (owned by Watchdog)"
            elif err == _ERROR_ALREADY_EXISTS:
                self._owns_mutex = False
                self.status = "SHARED"
                self.detail = "Multi-instance mutex already held externally"
            else:
                self._owns_mutex = False
                self.status = "SHARED"
                self.detail = f"Multi-instance mutex opened (code {err})"
        else:
            self._handle = None
            self._owns_mutex = False
            self.status = "BLOCKED"
            self.detail = "Roblox already holds singletonEvent — close Roblox once to unlock"
        return self.status, self.detail

    def release(self) -> None:
        """Release and close the held mutex handle, if any."""
        if self._handle and _kernel32 is not None:
            try:
                if self._owns_mutex:
                    _kernel32.ReleaseMutex(self._handle)
            except Exception:
                pass
            try:
                _kernel32.CloseHandle(self._handle)
            except Exception:
                pass
        self._handle = None
        self._owns_mutex = False
        self.status = "DISABLED"
        self.detail = "Multi-instance lock disabled"


def _header_get_ci(headers: Any, name: str) -> str:
    """Case-insensitive HTTP header lookup compatible with HTTPMessage and dict mocks."""
    if headers is None:
        return ""
    target = name.lower()
    if hasattr(headers, "items"):
        for k, v in headers.items():
            if str(k).lower() == target:
                return str(v).strip()
    if hasattr(headers, "get"):
        val = headers.get(name) or headers.get(target)
        if val:
            return str(val).strip()
    return ""


def _extract_roblosecurity_from_headers(headers: Any) -> str:
    """Extract .ROBLOSECURITY cookie from one or multiple Set-Cookie headers."""
    if headers is None:
        return ""
    raw_cookies: list[str] = []
    if hasattr(headers, "get_all"):
        vals = headers.get_all("Set-Cookie") or []
        raw_cookies.extend(str(v) for v in vals)
    if not raw_cookies and hasattr(headers, "items"):
        for k, v in headers.items():
            if str(k).lower() == "set-cookie":
                if isinstance(v, (list, tuple)):
                    raw_cookies.extend(str(item) for item in v)
                else:
                    raw_cookies.append(str(v))
    for hdr in raw_cookies:
        m = _RE_SET_COOKIE_ROBLO.search(hdr)
        if m:
            val = normalize_cookie(m.group(1))
            if val:
                return val
    return ""


class RobloxAuthClient:
    """Minimal stdlib HTTP client for validating cookies, Quick Login, auth tickets, and share links."""

    def __init__(self, opener: Callable[..., Any] | None = None, timeout: float = 10.0) -> None:
        self._opener = opener or urllib.request.urlopen
        self._timeout = timeout

    def _open(self, req: urllib.request.Request) -> Any:
        return self._opener(req, timeout=self._timeout)

    def _send_post_with_csrf(
        self,
        url: str,
        *,
        body: bytes = b"",
        cookie: str | None = None,
        extra_headers: dict[str, str] | None = None,
    ) -> tuple[int, Any, bytes]:
        clean = ""
        if cookie is not None:
            clean = normalize_cookie(cookie)
            if not clean:
                raise RobloxAuthError("Empty .ROBLOSECURITY cookie")

        csrf = ""
        for attempt in range(2):
            headers = {
                "Referer": "https://www.roblox.com/",
                "Origin": "https://www.roblox.com",
                "User-Agent": USER_AGENT,
                "Content-Type": "application/json",
                "Accept": "application/json",
            }
            if clean:
                headers["Cookie"] = f".ROBLOSECURITY={clean}"
            if extra_headers:
                headers.update(extra_headers)
            if csrf:
                headers["X-CSRF-TOKEN"] = csrf
            req = urllib.request.Request(url, data=body, headers=headers, method="POST")
            try:
                with self._open(req) as resp:
                    status = int(getattr(resp, "status", 200))
                    raw = resp.read()
                    return status, resp.headers, raw
            except urllib.error.HTTPError as exc:
                if exc.code == 403 and attempt == 0:
                    token = _header_get_ci(exc.headers, "x-csrf-token")
                    if token:
                        csrf = token
                        continue
                if exc.code in (401, 403):
                    raise RobloxAuthError(f"Roblox rejected cookie or CSRF token (HTTP {exc.code})") from exc
                raise RobloxTransientError(f"Roblox HTTP error {exc.code} at {url}") from exc
            except (urllib.error.URLError, TimeoutError, OSError) as exc:
                raise RobloxTransientError(f"Network error contacting Roblox: {exc}") from exc

        raise RobloxAuthError("Roblox rejected authentication request after CSRF retry")

    def _post_with_csrf(
        self,
        url: str,
        cookie: str,
        *,
        body: bytes = b"",
        extra_headers: dict[str, str] | None = None,
    ) -> tuple[int, Any, bytes]:
        return self._send_post_with_csrf(url, body=body, cookie=cookie, extra_headers=extra_headers)

    def _post_anon_with_csrf(self, url: str, payload: dict[str, Any]) -> tuple[int, Any, bytes]:
        return self._send_post_with_csrf(url, body=json.dumps(payload).encode("utf-8"))

    def create_quick_login(self) -> QuickLoginSession:
        """Create a 6-character Roblox Quick Login code and privateKey."""
        _, _, raw = self._post_anon_with_csrf("https://apis.roblox.com/auth-token-service/v1/login/create", {})
        try:
            data = json.loads(raw.decode("utf-8", errors="replace"))
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            raise RobloxTransientError(f"Invalid Quick Login create response: {exc}") from exc
        code = str(data.get("code") or "").strip() if isinstance(data, dict) else ""
        private_key = str(data.get("privateKey") or "").strip() if isinstance(data, dict) else ""
        if not code or not private_key:
            raise RobloxTransientError("Roblox Quick Login did not return code/privateKey")
        return QuickLoginSession(
            code=code,
            private_key=private_key,
            status=str(data.get("status") or "Created"),
            expiration_time=str(data.get("expirationTime") or ""),
        )

    def poll_quick_login_status(self, code: str, private_key: str) -> dict[str, str]:
        """Poll Quick Login authorization status for the active code."""
        _, _, raw = self._post_anon_with_csrf(
            "https://apis.roblox.com/auth-token-service/v1/login/status",
            {"code": code, "privateKey": private_key},
        )
        try:
            data = json.loads(raw.decode("utf-8", errors="replace"))
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            raise RobloxTransientError(f"Invalid Quick Login status response: {exc}") from exc
        if not isinstance(data, dict):
            raise RobloxTransientError("Unexpected Quick Login status payload")
        return {
            "status": str(data.get("status") or ""),
            "accountName": str(data.get("accountName") or ""),
            "expirationTime": str(data.get("expirationTime") or ""),
        }

    def cancel_quick_login(self, code: str, private_key: str) -> None:
        """Best-effort cancel of an unused Quick Login code."""
        if not code or not private_key:
            return
        try:
            self._post_anon_with_csrf(
                "https://apis.roblox.com/auth-token-service/v1/login/cancel",
                {"code": code, "privateKey": private_key},
            )
        except Exception:
            pass

    def exchange_quick_login(self, code: str, private_key: str) -> tuple[str, dict[str, str]]:
        """Exchange a Validated Quick Login session for (.ROBLOSECURITY cookie, user_info)."""
        _, headers, raw = self._post_anon_with_csrf(
            "https://auth.roblox.com/v2/login",
            {"ctype": "AuthToken", "cvalue": code, "password": private_key},
        )
        cookie = _extract_roblosecurity_from_headers(headers)
        if not cookie:
            raise RobloxAuthError("Roblox login response did not include .ROBLOSECURITY cookie")

        user_info: dict[str, str] | None = None
        try:
            data = json.loads(raw.decode("utf-8", errors="replace"))
            u = data.get("user") if isinstance(data, dict) else None
            if isinstance(u, dict) and "id" in u and "name" in u:
                user_info = {
                    "id": str(u["id"]),
                    "name": str(u["name"]),
                    "displayName": str(u.get("displayName") or u["name"]),
                }
        except (json.JSONDecodeError, UnicodeDecodeError):
            user_info = None

        if user_info is None:
            user_info = self.fetch_authenticated_user(cookie)
        return cookie, user_info

    def fetch_authenticated_user(self, cookie: str) -> dict[str, str]:
        """Validate cookie against users.roblox.com and return {'id', 'name', 'displayName'}."""
        clean = normalize_cookie(cookie)
        if not clean:
            raise RobloxAuthError("Empty .ROBLOSECURITY cookie")
        req = urllib.request.Request(
            "https://users.roblox.com/v1/users/authenticated",
            headers={
                "Cookie": f".ROBLOSECURITY={clean}",
                "User-Agent": USER_AGENT,
                "Accept": "application/json",
            },
            method="GET",
        )
        try:
            with self._open(req) as resp:
                raw = resp.read().decode("utf-8", errors="replace")
        except urllib.error.HTTPError as exc:
            if exc.code in (401, 403):
                raise RobloxAuthError(f"Cookie expired or invalid (HTTP {exc.code})") from exc
            raise RobloxTransientError(f"User check HTTP {exc.code}") from exc
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            raise RobloxTransientError(f"Network error checking user: {exc}") from exc

        try:
            data = json.loads(raw)
        except json.JSONDecodeError as exc:
            raise RobloxTransientError(f"Invalid JSON from users.roblox.com: {exc}") from exc

        if not isinstance(data, dict) or "id" not in data or "name" not in data:
            raise RobloxAuthError("Unexpected response from users.roblox.com (cookie may be invalid)")

        return {
            "id": str(data["id"]),
            "name": str(data["name"]),
            "displayName": str(data.get("displayName") or data["name"]),
        }

    def fetch_auth_ticket(self, cookie: str) -> str:
        """Obtain a single-use rbx-authentication-ticket for launching RobloxPlayerBeta.exe."""
        _, headers, _ = self._post_with_csrf("https://auth.roblox.com/v1/authentication-ticket", cookie)
        ticket = _header_get_ci(headers, "rbx-authentication-ticket")
        if not ticket:
            raise RobloxAuthError("Roblox did not return rbx-authentication-ticket (cookie expired or blocked)")
        return ticket

    def resolve_share_link(self, cookie: str, code: str, link_type: str = "Server") -> tuple[str, str]:
        """Resolve a roblox.com/share?code=... link into (place_id, link_code) when possible."""
        if not code:
            return "", ""
        payload = json.dumps({"linkId": code, "linkType": link_type}).encode("utf-8")
        try:
            _, _, raw = self._post_with_csrf(
                "https://apis.roblox.com/sharelinks/v1/resolve-link",
                cookie,
                body=payload,
            )
            data = json.loads(raw.decode("utf-8", errors="replace"))
        except (RobloxAuthError, RobloxTransientError, json.JSONDecodeError, UnicodeDecodeError):
            return "", ""

        if not isinstance(data, dict):
            return "", ""
        invite = data.get("privateServerInviteData")
        if isinstance(invite, dict):
            pid = str(invite.get("placeId") or "").strip()
            lc = str(invite.get("linkCode") or "").strip()
            return pid, lc
        return "", ""

    def fetch_avatar_headshots(self, user_ids: list[str]) -> dict[str, str]:
        """Fetch circular 150x150 Roblox avatar headshot URLs for given numeric user IDs."""
        clean_ids: list[str] = []
        seen: set[str] = set()
        for uid in user_ids:
            val = str(uid or "").strip()
            if val.isdigit() and val not in seen:
                seen.add(val)
                clean_ids.append(val)
        if not clean_ids:
            return {}

        url = (
            "https://thumbnails.roblox.com/v1/users/avatar-headshot"
            f"?userIds={','.join(clean_ids[:50])}&size=150x150&format=Png&isCircular=true"
        )
        req = urllib.request.Request(
            url,
            headers={"User-Agent": USER_AGENT, "Accept": "application/json"},
            method="GET",
        )
        try:
            with self._open(req) as resp:
                data = json.loads(resp.read().decode("utf-8", errors="replace"))
        except Exception:
            return {}

        items = data.get("data") if isinstance(data, dict) else None
        if not isinstance(items, list):
            return {}
        out: dict[str, str] = {}
        for item in items:
            if not isinstance(item, dict):
                continue
            tid = str(item.get("targetId") or "").strip()
            img = str(item.get("imageUrl") or "").strip()
            if tid and img and item.get("state") == "Completed":
                out[tid] = img
        return out

    def fetch_game_info(self, place_id: str) -> dict[str, str]:
        """Fetch Roblox experience name, universeId, and icon URL for a numeric place_id."""
        pid = str(place_id or "").strip()
        if not pid.isdigit():
            raise ValueError(f"Invalid place_id {place_id!r}: must contain digits only")

        universe_id = ""
        name = ""
        icon_url = ""

        try:
            req_uni = urllib.request.Request(
                f"https://apis.roblox.com/universes/v1/places/{pid}/universe",
                headers={"User-Agent": USER_AGENT, "Accept": "application/json"},
                method="GET",
            )
            with self._open(req_uni) as resp:
                u_data = json.loads(resp.read().decode("utf-8", errors="replace"))
            if isinstance(u_data, dict) and u_data.get("universeId"):
                universe_id = str(u_data["universeId"]).strip()
        except Exception:
            universe_id = ""

        if universe_id:
            try:
                req_game = urllib.request.Request(
                    f"https://games.roblox.com/v1/games?universeIds={universe_id}",
                    headers={"User-Agent": USER_AGENT, "Accept": "application/json"},
                    method="GET",
                )
                with self._open(req_game) as resp:
                    g_data = json.loads(resp.read().decode("utf-8", errors="replace"))
                items = g_data.get("data") if isinstance(g_data, dict) else None
                if isinstance(items, list) and items and isinstance(items[0], dict):
                    name = str(items[0].get("name") or "").strip()
            except Exception:
                pass

            try:
                req_icon = urllib.request.Request(
                    f"https://thumbnails.roblox.com/v1/games/icons?universeIds={universe_id}&size=150x150&format=Png&isCircular=false",
                    headers={"User-Agent": USER_AGENT, "Accept": "application/json"},
                    method="GET",
                )
                with self._open(req_icon) as resp:
                    i_data = json.loads(resp.read().decode("utf-8", errors="replace"))
                i_items = i_data.get("data") if isinstance(i_data, dict) else None
                if isinstance(i_items, list) and i_items and isinstance(i_items[0], dict):
                    if i_items[0].get("state") == "Completed":
                        icon_url = str(i_items[0].get("imageUrl") or "").strip()
            except Exception:
                pass

        return {
            "place_id": pid,
            "universe_id": universe_id,
            "name": name or f"Place {pid}",
            "icon_url": icon_url,
        }


def generate_browser_tracker_id() -> str:
    """Generate a unique 13-digit browserTrackerId to bind launch -> Roblox Player log."""
    return str(random.randint(10**12, 10**13 - 1))


def build_player_protocol_uri(
    place_id: str,
    auth_ticket: str,
    *,
    private_server_url: str = "",
    browser_tracker_id: str = "",
    resolved_link_code: str = "",
    job_id: str = "",
    launch_time_ms: int | None = None,
) -> tuple[str, str]:
    """Build a `roblox-player:` launch string with auth ticket and return (uri, browser_tracker_id)."""
    pid = str(place_id or "").strip()
    if not pid.isdigit():
        raise ValueError(f"Invalid place_id {place_id!r}: must contain digits only")
    if not auth_ticket:
        raise ValueError("auth_ticket must not be empty")

    btid = str(browser_tracker_id or "").strip() or generate_browser_tracker_id()
    lt = int(launch_time_ms if launch_time_ms is not None else time.time() * 1000)

    link_code = (resolved_link_code or "").strip() or extract_private_server_code(private_server_url)
    if link_code:
        place_launcher = (
            f"https://assetgame.roblox.com/game/PlaceLauncher.ashx"
            f"?request=RequestPrivateGame&browserTrackerId={btid}&placeId={pid}&linkCode={link_code}"
        )
    elif job_id:
        place_launcher = (
            f"https://assetgame.roblox.com/game/PlaceLauncher.ashx"
            f"?request=RequestGameJob&browserTrackerId={btid}&placeId={pid}&gameId={job_id}"
        )
    else:
        place_launcher = (
            f"https://assetgame.roblox.com/game/PlaceLauncher.ashx"
            f"?request=RequestGame&browserTrackerId={btid}&placeId={pid}&isPlayTogetherGame=false"
        )

    encoded_pl = urllib.parse.quote(place_launcher, safe="")
    uri = (
        f"roblox-player:1+launchmode:play+gameinfo:{auth_ticket}"
        f"+launchtime:{lt}+placelauncherurl:{encoded_pl}"
        f"+browsertrackerid:{btid}+robloxLocale:en_us+gameLocale:en_us+channel:+LaunchExp:InApp"
    )
    return uri, btid


@dataclass
class AccountProfile:
    account_id: str
    alias: str = ""
    username: str = ""
    display_name: str = ""
    user_id: str = ""
    enabled: bool = True
    place_id: str = ""
    private_server_url: str = ""
    encrypted_cookie: str = ""
    last_used_at: float = 0.0
    game_preset_id: str = ""
    join_mode: str = "auto"  # auto | public | private | job
    job_id: str = ""
    disconnect_grace_sec: int | None = None
    teleport_grace_sec: int | None = None
    relaunch_cooldown_sec: int | None = None
    join_timeout_sec: int | None = None
    max_retries: int = 0
    periodic_restart_min: int = 0
    group_tag: str = ""

    @property
    def label(self) -> str:
        if self.alias and self.username and self.alias.lower() != self.username.lower():
            return f"{self.alias} ({self.username})"
        return self.alias or self.username or self.account_id

    @classmethod
    def new_id(cls) -> str:
        return uuid.uuid4().hex[:10]


class AccountStore:
    """Persists multi-account profiles to JSON with DPAPI-encrypted .ROBLOSECURITY tokens."""

    def __init__(
        self,
        path: str | Path,
        *,
        protect_fn: Callable[[str], str] = protect_secret,
        unprotect_fn: Callable[[str], str] = unprotect_secret,
    ) -> None:
        self.path = Path(path)
        self._protect = protect_fn
        self._unprotect = unprotect_fn

    def encrypt_cookie(self, raw_cookie: str) -> str:
        clean = normalize_cookie(raw_cookie)
        if not clean:
            raise ValueError("Cookie cannot be empty")
        return self._protect(clean)

    def decrypt_cookie(self, profile: AccountProfile) -> str:
        if not profile.encrypted_cookie:
            raise RobloxAuthError(f"No stored cookie for account {profile.label}")
        try:
            return self._unprotect(profile.encrypted_cookie)
        except Exception as exc:
            raise RobloxAuthError(f"Failed to decrypt cookie for {profile.label}: {exc}") from exc

    def load(self) -> list[AccountProfile]:
        if not self.path.exists():
            return []
        try:
            data = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            return []

        items = data.get("accounts") if isinstance(data, dict) else data
        if not isinstance(items, list):
            return []

        def _opt_pos_int(raw: Any) -> int | None:
            if raw is None or raw == "":
                return None
            try:
                v = int(float(raw))
                return v if v >= 1 else None
            except (TypeError, ValueError):
                return None

        def _nonneg_int(raw: Any) -> int:
            try:
                return max(0, int(float(raw or 0)))
            except (TypeError, ValueError):
                return 0

        result: list[AccountProfile] = []
        for row in items:
            if not isinstance(row, dict):
                continue
            acc_id = str(row.get("account_id") or "").strip() or AccountProfile.new_id()
            jm = str(row.get("join_mode") or "auto").strip().lower()
            if jm not in ("auto", "public", "private", "job"):
                jm = "auto"
            result.append(
                AccountProfile(
                    account_id=acc_id,
                    alias=str(row.get("alias") or "").strip(),
                    username=str(row.get("username") or "").strip(),
                    display_name=str(row.get("display_name") or "").strip(),
                    user_id=str(row.get("user_id") or "").strip(),
                    enabled=bool(row.get("enabled", True)),
                    place_id=str(row.get("place_id") or "").strip(),
                    private_server_url=str(row.get("private_server_url") or "").strip(),
                    encrypted_cookie=str(row.get("encrypted_cookie") or "").strip(),
                    last_used_at=float(row.get("last_used_at") or 0.0),
                    game_preset_id=str(row.get("game_preset_id") or "").strip(),
                    join_mode=jm,
                    job_id=str(row.get("job_id") or "").strip(),
                    disconnect_grace_sec=_opt_pos_int(row.get("disconnect_grace_sec")),
                    teleport_grace_sec=_opt_pos_int(row.get("teleport_grace_sec")),
                    relaunch_cooldown_sec=_opt_pos_int(row.get("relaunch_cooldown_sec")),
                    join_timeout_sec=_opt_pos_int(row.get("join_timeout_sec")),
                    max_retries=_nonneg_int(row.get("max_retries")),
                    periodic_restart_min=_nonneg_int(row.get("periodic_restart_min")),
                    group_tag=str(row.get("group_tag") or "").strip(),
                )
            )
        return result

    def save(self, accounts: list[AccountProfile]) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "version": 1,
            "accounts": [asdict(acc) for acc in accounts],
        }
        tmp_path = self.path.with_suffix(self.path.suffix + ".tmp")
        tmp_path.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        tmp_path.replace(self.path)


def list_monitors() -> list[dict[str, Any]]:
    """Enumerate connected Windows displays (work area), sorting Primary monitor first."""
    fallback = [{"index": 0, "primary": True, "left": 0, "top": 0, "width": 1920, "height": 1040, "label": "Primary (1920x1040)"}]
    if os.name != "nt" or _user32 is None or wintypes is None:
        return fallback

    monitors: list[dict[str, Any]] = []
    mon_enum_proc = ctypes.WINFUNCTYPE(
        ctypes.c_bool, wintypes.HMONITOR, wintypes.HDC, ctypes.POINTER(_RECT), wintypes.LPARAM
    )

    def _mon_cb(hmon: int, _hdc: int, _lprect: Any, _lparam: int) -> bool:
        info = _MONITORINFO()
        info.cbSize = ctypes.sizeof(_MONITORINFO)
        if _user32.GetMonitorInfoW(hmon, ctypes.byref(info)):
            w = max(320, info.rcWork.right - info.rcWork.left)
            h = max(240, info.rcWork.bottom - info.rcWork.top)
            is_prim = bool(info.dwFlags & 1)
            monitors.append(
                {
                    "primary": is_prim,
                    "left": int(info.rcWork.left),
                    "top": int(info.rcWork.top),
                    "width": int(w),
                    "height": int(h),
                }
            )
        return True

    try:
        _user32.EnumDisplayMonitors(None, None, mon_enum_proc(_mon_cb), 0)
    except Exception:
        return fallback

    if not monitors:
        work = _RECT(0, 0, 1920, 1040)
        try:
            _user32.SystemParametersInfoW(_SPI_GETWORKAREA, 0, ctypes.byref(work), 0)
            w = max(320, work.right - work.left)
            h = max(240, work.bottom - work.top)
            return [{"index": 0, "primary": True, "left": int(work.left), "top": int(work.top), "width": int(w), "height": int(h), "label": f"Primary ({w}x{h})"}]
        except Exception:
            return fallback

    monitors.sort(key=lambda m: (not m["primary"], m["left"], m["top"]))
    for idx, m in enumerate(monitors):
        m["index"] = idx
        tag = "Primary" if m["primary"] else f"Monitor {idx + 1}"
        m["label"] = f"{tag} ({m['width']}x{m['height']})"
    return monitors


def arrange_roblox_windows(
    pids: list[int],
    pid_titles: dict[int, str] | None = None,
    *,
    monitor_index: int = 0,
    mode: str = "grid",
    custom_width: int = 800,
    custom_height: int = 600,
) -> int:
    """Tile or arrange visible main Roblox windows on the selected monitor work area."""
    if os.name != "nt" or _user32 is None or not pids:
        return 0

    target_set = set(pids)
    best_hwnd_by_pid: dict[int, tuple[int, int]] = {}  # pid -> (area, hwnd)

    wnd_enum_proc = ctypes.WINFUNCTYPE(ctypes.c_bool, wintypes.HWND, wintypes.LPARAM)

    def _cb(hwnd: int, _lparam: int) -> bool:
        if not _user32.IsWindowVisible(hwnd):
            return True
        pid = wintypes.DWORD()
        _user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if pid.value not in target_set:
            return True
        rect = _RECT()
        if not _user32.GetWindowRect(hwnd, ctypes.byref(rect)):
            return True
        width = rect.right - rect.left
        height = rect.bottom - rect.top
        if width < 100 or height < 100:
            return True
        area = width * height
        prev = best_hwnd_by_pid.get(pid.value)
        if prev is None or area > prev[0]:
            best_hwnd_by_pid[pid.value] = (area, hwnd)
        return True

    try:
        _user32.EnumWindows(wnd_enum_proc(_cb), 0)
    except OSError:
        return 0

    ordered_items: list[tuple[int, int]] = []
    for pid in pids:
        hit = best_hwnd_by_pid.get(pid)
        if hit is not None:
            ordered_items.append((pid, hit[1]))

    if not ordered_items:
        return 0

    mons = list_monitors()
    mon = mons[min(max(0, int(monitor_index)), len(mons) - 1)]
    work_x = mon["left"]
    work_y = mon["top"]
    work_w = max(320, mon["width"])
    work_h = max(240, mon["height"])

    n = len(ordered_items)
    arranged = 0
    if mode == "custom_size":
        win_w = max(320, min(int(custom_width or 800), work_w))
        win_h = max(240, min(int(custom_height or 600), work_h))
        cols = max(1, work_w // win_w)
        rows = max(1, work_h // win_h)
        per_page = cols * rows
        for idx, (pid, hwnd) in enumerate(ordered_items):
            slot_idx = idx % per_page
            cascade = (idx // per_page) * 28
            row = slot_idx // cols
            col = slot_idx % cols
            x = min(work_x + col * win_w + cascade, work_x + work_w - win_w)
            y = min(work_y + row * win_h + cascade, work_y + work_h - win_h)
            try:
                _user32.ShowWindow(hwnd, _SW_RESTORE)
                _user32.MoveWindow(hwnd, x, y, win_w, win_h, True)
                if pid_titles and pid in pid_titles:
                    _user32.SetWindowTextW(hwnd, f"Roblox — {pid_titles[pid]}")
                arranged += 1
            except OSError:
                continue
        return arranged

    cols = math.ceil(math.sqrt(n))
    rows = math.ceil(n / cols)
    cell_w = work_w // cols
    cell_h = work_h // rows

    for idx, (pid, hwnd) in enumerate(ordered_items):
        row = idx // cols
        col = idx % cols
        x = work_x + col * cell_w
        y = work_y + row * cell_h
        try:
            _user32.ShowWindow(hwnd, _SW_RESTORE)
            _user32.MoveWindow(hwnd, x, y, cell_w, cell_h, True)
            if pid_titles and pid in pid_titles:
                _user32.SetWindowTextW(hwnd, f"Roblox — {pid_titles[pid]}")
            arranged += 1
        except OSError:
            continue
    return arranged


def send_discord_webhook(
    webhook_url: str,
    title: str,
    description: str,
    *,
    color: int = 0x22C55E,
    opener: Callable[..., Any] | None = None,
) -> tuple[bool, str]:
    """Send a concise status embed to a Discord Webhook URL."""
    url = (webhook_url or "").strip()
    if not url.startswith(("https://discord.com/api/webhooks/", "https://discordapp.com/api/webhooks/")):
        return False, "Invalid Discord Webhook URL (must start with https://discord.com/api/webhooks/)"

    payload = json.dumps(
        {
            "username": "Rainblox Watchdog",
            "embeds": [{"title": title[:256], "description": description[:2000], "color": int(color)}],
        }
    ).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=payload,
        headers={"Content-Type": "application/json", "User-Agent": "Rainblox/2.0"},
        method="POST",
    )
    open_fn = opener or urllib.request.urlopen
    try:
        with open_fn(req, timeout=6.0) as _resp:
            return True, ""
    except urllib.error.HTTPError as exc:
        return False, f"Discord HTTP {exc.code}"
    except Exception as exc:
        return False, str(exc)


def parse_target_override(raw: str, fallback_place_id: str) -> tuple[str, str]:
    """Parse an override string (Place ID, game URL, share URL, or linkCode) into (place_id, private_server_url)."""
    text = (raw or "").strip()
    if not text:
        return fallback_place_id, ""
    if text.isdigit():
        return text, ""
    m_game = _RE_GAMES_URL.search(text)
    if m_game:
        pid = m_game.group(1)
        code = extract_private_server_code(text)
        return (pid, text) if code else (pid, "")
    if "/share" in text.lower() and "code=" in text.lower() and extract_private_server_code(text):
        return fallback_place_id, text
    if extract_private_server_code(text):
        return fallback_place_id, text
    raise ValueError(f"Invalid target override {raw!r}: enter a Place ID, Roblox URL, or Private Server code")


def format_relative_time_th(epoch_ts: float, now_ts: float | None = None) -> str:
    """Format a Unix timestamp as a concise Thai relative time string."""
    if not epoch_ts or epoch_ts <= 0:
        return "ยังไม่เคยเปิด"
    now = time.time() if now_ts is None else now_ts
    diff = max(0.0, now - epoch_ts)
    if diff < 60:
        return "เมื่อสักครู่"
    if diff < 3600:
        return f"{int(diff // 60)} นาทีที่แล้ว"
    if diff < 86400:
        return f"{int(diff // 3600)} ชม. ที่แล้ว"
    return f"{int(diff // 86400)} วันที่แล้ว"


def fetch_avatar_headshot_urls(
    user_ids: list[str],
    *,
    opener: Callable[..., Any] | None = None,
    timeout: float = 8.0,
) -> dict[str, str]:
    """Fetch circular 150x150 Roblox avatar headshot URLs for the given numeric user IDs."""
    clean_ids: list[str] = []
    seen: set[str] = set()
    for uid in user_ids:
        s = str(uid or "").strip()
        if s.isdigit() and s not in seen:
            seen.add(s)
            clean_ids.append(s)
    if not clean_ids:
        return {}

    open_fn = opener or urllib.request.urlopen
    url = (
        "https://thumbnails.roblox.com/v1/users/avatar-headshot"
        f"?userIds={','.join(clean_ids)}&size=150x150&format=Png&isCircular=true"
    )
    req = urllib.request.Request(
        url,
        headers={"User-Agent": USER_AGENT, "Accept": "application/json"},
        method="GET",
    )
    try:
        with open_fn(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
        data = json.loads(raw)
    except Exception:
        return {}

    items = data.get("data") if isinstance(data, dict) else None
    if not isinstance(items, list):
        return {}
    result: dict[str, str] = {}
    for entry in items:
        if not isinstance(entry, dict):
            continue
        if str(entry.get("state") or "") == "Completed":
            tid = str(entry.get("targetId") or "").strip()
            img = str(entry.get("imageUrl") or "").strip()
            if tid and img.startswith("https://"):
                result[tid] = img
    return result


def download_avatar_bytes(
    url: str,
    *,
    opener: Callable[..., Any] | None = None,
    timeout: float = 8.0,
) -> bytes:
    """Download avatar image bytes from a validated HTTPS Roblox thumbnail URL."""
    if not url or not url.startswith("https://"):
        return b""
    open_fn = opener or urllib.request.urlopen
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT}, method="GET")
    try:
        with open_fn(req, timeout=timeout) as resp:
            data = resp.read()
        return data if isinstance(data, bytes) else b""
    except Exception:
        return b""


def get_roblox_version_label(exe_path: str | Path | None) -> str:
    """Extract the installed Roblox version folder label (e.g. version-xxxx) from exe path."""
    if not exe_path:
        return "ไม่พบเวอร์ชัน"
    parent_name = Path(exe_path).parent.name
    if parent_name.lower().startswith("version-"):
        return parent_name
    return parent_name or "ไม่พบเวอร์ชัน"
