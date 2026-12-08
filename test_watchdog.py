"""Unit tests for Roblox Auto-Rejoin Watchdog and Luau companion."""
from __future__ import annotations

import io
import json
import os
import tempfile
import unittest
import urllib.error
import urllib.parse
import urllib.request
import uuid
from email.message import Message
from pathlib import Path

from luaparser import ast as lua_ast

import app as app_mod
from multi_account import (
    AccountProfile,
    AccountStore,
    MultiInstanceGuard,
    QuickLoginSession,
    RobloxAuthClient,
    RobloxAuthError,
    build_player_protocol_uri,
    normalize_cookie,
    protect_secret,
    redact_launch_uri,
    send_discord_webhook,
    unprotect_secret,
)
from watchdog_core import (
    DEFAULT_PLACE_ID,
    LogStateParser,
    MultiWatchdogController,
    WatchdogController,
    build_launch_uri,
    clear_roblox_shared_cookies,
    extract_private_server_code,
    find_latest_roblox_log,
    find_roblox_player_exe,
    launch_roblox_protocol,
    launch_roblox_uri,
    load_config,
    parse_target_override,
    save_config,
    scan_roblox_log_metadata,
)
from web_server import WatchdogWebServer

BASE_DIR = Path(__file__).resolve().parent


class FakeClock:
    def __init__(self, start: float = 100.0) -> None:
        self.t = start

    def __call__(self) -> float:
        return self.t

    def advance(self, sec: float) -> float:
        self.t += sec
        return self.t


class WatchdogTests(unittest.TestCase):
    def test_uri_public_and_private_servers(self) -> None:
        self.assertEqual(
            build_launch_uri("8304191830", ""),
            "roblox://experiences/start?placeId=8304191830",
        )
        self.assertEqual(
            build_launch_uri(
                "8304191830",
                "https://www.roblox.com/games/8304191830/Anime-Adventures?privateServerLinkCode=9988776655",
            ),
            "roblox://experiences/start?placeId=8304191830&linkCode=9988776655",
        )
        self.assertEqual(
            build_launch_uri(
                "8304191830",
                "https://www.roblox.com/share?code=abc123XYZ&type=Server",
            ),
            "roblox://navigation/share_links?code=abc123XYZ&type=Server",
        )
        self.assertEqual(extract_private_server_code("mySecretCode123"), "mySecretCode123")
        self.assertEqual(
            build_launch_uri("8304191830", "mySecretCode123"),
            "roblox://experiences/start?placeId=8304191830&linkCode=mySecretCode123",
        )
        with self.assertRaises(ValueError):
            build_launch_uri("not_a_number", "")
        with self.assertRaises(ValueError):
            build_launch_uri("8304191830", "invalid url without code!")

    def test_normal_teleport_does_not_relaunch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp)
            log_file = log_dir / "0.748.0_20261125T142218Z_Player_TEST_last.log"
            log_file.write_text(
                "2026-11-25T14:22:44Z [FLog::Output] ! Joining game 'aaa' place 8304191830 at 56.10.120.4\n"
                "2026-11-25T14:22:45Z [DFLog::NetworkClient] Connection accepted from 56.10.120.4|52120\n",
                encoding="utf-8",
            )
            clock = FakeClock()
            kills: list[str] = []
            launches: list[str] = []

            ctrl = WatchdogController(
                {"place_id": DEFAULT_PLACE_ID, "disconnect_grace_sec": 12, "teleport_grace_sec": 25},
                log_dir=log_dir,
                get_pids_fn=lambda: [1234],
                kill_fn=lambda: kills.append("kill"),
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: True,
                clock_fn=clock,
                post_kill_delay_sec=0.0,
            )

            snap = ctrl.step()
            self.assertEqual(snap.status, "IN_GAME")

            # Exact Roblox 0.748 Lobby -> Match teleport log sequence
            with open(log_file, "a", encoding="utf-8") as fh:
                fh.write(
                    "2026-11-25T14:23:19Z [FLog::UgcExperienceController] UgcExperienceController: doTeleport: joinScriptUrl\n"
                    "2026-11-25T14:23:19Z [DFLog::NetworkClient] Client:Disconnect\n"
                    "2026-11-25T14:23:19Z [FLog::Network] Sending disconnect with reason: 285\n"
                    "2026-11-25T14:23:19Z [FLog::Network] Connection lost: connectMode: Disconnect ASAP\n"
                )
            snap = ctrl.step()
            self.assertEqual(snap.status, "TELEPORTING")

            # Advance past disconnect_grace_sec (12s) while still inside teleport_grace_sec (25s)
            clock.advance(15.0)
            snap = ctrl.step()
            self.assertEqual(snap.status, "TELEPORTING")
            self.assertEqual(len(kills), 0)
            self.assertEqual(len(launches), 0)

            with open(log_file, "a", encoding="utf-8") as fh:
                fh.write(
                    "2026-11-25T14:23:20Z [FLog::Output] ! Joining game 'bbb' place 14229762361 at 56.69.31.219\n"
                    "2026-11-25T14:23:21Z [DFLog::NetworkClient] Connection accepted from 56.69.31.219|64565\n"
                )
            snap = ctrl.step()
            self.assertEqual(snap.status, "IN_GAME")
            self.assertEqual(snap.place_id, "14229762361")
            self.assertEqual(len(kills), 0)
            self.assertEqual(len(launches), 0)

    def test_disconnect_after_grace_triggers_relaunch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp)
            log_file = log_dir / "0.748.0_20261125_Player_DISC_last.log"
            log_file.write_text(
                "! Joining game 'aaa' place 8304191830 at 1.2.3.4\n"
                "[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                encoding="utf-8",
            )
            clock = FakeClock()
            kills: list[str] = []
            launches: list[str] = []

            ctrl = WatchdogController(
                {"place_id": "8304191830", "disconnect_grace_sec": 12, "relaunch_cooldown_sec": 45},
                log_dir=log_dir,
                get_pids_fn=lambda: [2222],
                kill_fn=lambda: kills.append("kill"),
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: True,
                clock_fn=clock,
                post_kill_delay_sec=0.0,
            )

            self.assertEqual(ctrl.step().status, "IN_GAME")

            with open(log_file, "a", encoding="utf-8") as fh:
                fh.write("[FLog::Network] Sending disconnect with reason: 277\n")

            snap = ctrl.step()
            self.assertEqual(snap.status, "DISCONNECTED")
            self.assertEqual(len(launches), 0)

            clock.advance(8.0)
            snap = ctrl.step()
            self.assertEqual(snap.status, "DISCONNECTED")
            self.assertEqual(len(launches), 0)

            clock.advance(5.0)  # Total 13s >= 12s grace
            snap = ctrl.step()
            self.assertEqual(snap.status, "LAUNCHING")
            self.assertEqual(kills, ["kill"])
            self.assertEqual(launches, ["roblox://experiences/start?placeId=8304191830"])
            self.assertEqual(snap.rejoin_count, 1)

    def test_crash_missing_process_triggers_relaunch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            kills: list[str] = []
            launches: list[str] = []

            ctrl = WatchdogController(
                {"place_id": "8304191830", "relaunch_cooldown_sec": 45},
                log_dir=Path(tmp),
                get_pids_fn=lambda: [],
                kill_fn=lambda: kills.append("kill"),
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: True,
                clock_fn=clock,
                post_kill_delay_sec=0.0,
            )

            snap = ctrl.step()
            self.assertEqual(snap.status, "LAUNCHING")
            self.assertEqual(len(kills), 0)
            self.assertEqual(launches, ["roblox://experiences/start?placeId=8304191830"])

            clock.advance(5.0)
            snap2 = ctrl.step()
            self.assertEqual(snap2.status, "COOLDOWN")
            self.assertEqual(len(launches), 1)

    def test_return_to_home_app_triggers_relaunch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp)
            log_file = log_dir / "0.748.0_20261125_Player_HOME_last.log"
            log_file.write_text(
                "[FLog::SingleSurfaceApp] returnToLuaApp: (stage:UGCGame).\n"
                "[FLog::UgcExperienceController] UgcExperienceController: finalized\n",
                encoding="utf-8",
            )
            clock = FakeClock()
            kills: list[str] = []
            launches: list[str] = []

            ctrl = WatchdogController(
                {"place_id": "8304191830", "disconnect_grace_sec": 12},
                log_dir=log_dir,
                get_pids_fn=lambda: [3333],
                kill_fn=lambda: kills.append("kill"),
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: True,
                clock_fn=clock,
                post_kill_delay_sec=0.0,
            )

            snap = ctrl.step()
            self.assertEqual(snap.status, "HOME_APP")
            self.assertEqual(len(launches), 0)

            clock.advance(13.0)
            snap = ctrl.step()
            self.assertEqual(snap.status, "LAUNCHING")
            self.assertEqual(kills, ["kill"])
            self.assertEqual(launches, ["roblox://experiences/start?placeId=8304191830"])

    def test_offline_waits_then_relaunches_when_online(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            net = {"online": False}
            launches: list[str] = []

            ctrl = WatchdogController(
                {"place_id": "8304191830", "require_internet": True},
                log_dir=Path(tmp),
                get_pids_fn=lambda: [],
                kill_fn=lambda: None,
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: net["online"],
                clock_fn=clock,
                post_kill_delay_sec=0.0,
            )

            snap = ctrl.step()
            self.assertEqual(snap.status, "OFFLINE")
            self.assertEqual(len(launches), 0)

            net["online"] = True
            snap2 = ctrl.step()
            self.assertEqual(snap2.status, "LAUNCHING")
            self.assertEqual(len(launches), 1)

    def test_config_roundtrip(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "config.json"
            save_config(
                p,
                {
                    "place_id": "8304191830",
                    "private_server_url": "abc12345",
                    "disconnect_grace_sec": 15,
                    "auto_start_watchdog": True,
                },
            )
            loaded = load_config(p)
            self.assertEqual(loaded["place_id"], "8304191830")
            self.assertEqual(loaded["private_server_url"], "abc12345")
            self.assertEqual(loaded["disconnect_grace_sec"], 15)
            self.assertEqual(loaded["teleport_grace_sec"], 25)
            self.assertTrue(loaded["auto_start_watchdog"])

    def test_luau_syntax(self) -> None:
        src = (BASE_DIR / "auto_reconnect.lua").read_text(encoding="utf-8")
        lua_ast.parse(src)

    def test_tray_only_process_triggers_relaunch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            state = {"all": [6112], "vis": []}
            kills: list[str] = []
            launches: list[str] = []

            def fake_kill() -> tuple[bool, str]:
                kills.append("kill")
                state["all"] = []
                return True, ""

            ctrl = WatchdogController(
                {"place_id": "8304191830", "tray_grace_sec": 6},
                log_dir=Path(tmp),
                get_pids_fn=lambda: list(state["all"]),
                get_visible_pids_fn=lambda _: list(state["vis"]),
                kill_fn=fake_kill,
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: True,
                clock_fn=clock,
                post_kill_delay_sec=0.0,
            )

            snap = ctrl.step()
            self.assertEqual(snap.status, "TRAY_ONLY")
            self.assertEqual(snap.visible_pids, [])
            self.assertEqual(len(launches), 0)

            clock.advance(4.0)
            snap = ctrl.step()
            self.assertEqual(snap.status, "TRAY_ONLY")
            self.assertEqual(len(launches), 0)

            clock.advance(3.0)  # Total 7s >= 6s tray_grace_sec
            snap = ctrl.step()
            self.assertEqual(snap.status, "LAUNCHING")
            self.assertEqual(kills, ["kill"])
            self.assertEqual(launches, ["roblox://experiences/start?placeId=8304191830"])

    def test_elevated_kill_failure_sets_need_admin_without_crash_launch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            launches: list[str] = []
            logs: list[str] = []

            ctrl = WatchdogController(
                {"place_id": "8304191830", "tray_grace_sec": 1},
                log_dir=Path(tmp),
                get_pids_fn=lambda: [6112],
                get_visible_pids_fn=lambda _: [],
                kill_fn=lambda: (False, "Access is denied"),
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: True,
                clock_fn=clock,
                on_log=logs.append,
                post_kill_delay_sec=0.0,
            )

            self.assertEqual(ctrl.step().status, "TRAY_ONLY")
            clock.advance(2.0)
            snap = ctrl.step()
            self.assertEqual(snap.status, "NEED_ADMIN")
            self.assertIn("Run as Admin", snap.last_event)
            self.assertEqual(len(launches), 0)

            # Second tick must not spam duplicate admin warnings or attempt crashing relaunch
            clock.advance(2.0)
            snap2 = ctrl.step()
            self.assertEqual(snap2.status, "NEED_ADMIN")
            self.assertEqual(len(launches), 0)
            admin_warns = [m for m in logs if "Access denied closing elevated Roblox process" in m]
            self.assertEqual(len(admin_warns), 1)

    def test_tray_log_skipped_and_lost_connection_reason_detected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp)
            game_log = log_dir / "0.748.0_20261202_Player_GAME_last.log"
            tray_log = log_dir / "0.749.0_20261202_Player_TRAY_last.log"

            game_log.write_text(
                "2026-12-02T16:20:00Z [FLog::Output] ! Joining game 'aaa' place 8304191830 at 1.2.3.4\n"
                "2026-12-02T16:20:01Z [DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                encoding="utf-8",
            )
            tray_log.write_text(
                "2026-12-02T16:40:42Z Warning [FLog::RobloxStarterNetworkStarterModule] userAgent: Roblox/WinInetRobloxApp/0.749.0 AppState/Tray\n"
                "2026-12-02T16:40:42Z Info [FLog::Systray] Systray initialized in sync mode\n",
                encoding="utf-8",
            )
            os.utime(game_log, (1000, 1000))
            os.utime(tray_log, (2000, 2000))  # Tray log strictly newer than game log

            self.assertEqual(find_latest_roblox_log(log_dir), game_log)

            parser = LogStateParser(now=10.0)
            self.assertEqual(parser.poll_file(game_log, now=10.0).state, "IN_GAME")

            with open(game_log, "a", encoding="utf-8") as fh:
                fh.write(
                    "2026-12-02T16:28:55Z Warning [FLog::Network] Lost connection with reason : This game has been disconnected\n"
                )
            self.assertEqual(parser.poll_file(game_log, now=20.0).state, "DISCONNECTED")

            with open(game_log, "a", encoding="utf-8") as fh:
                fh.write("2026-12-02T16:40:39Z [FLog::SingleSurfaceApp] leaveUGCGameInternal\n")
            self.assertEqual(parser.poll_file(game_log, now=25.0).state, "HOME_APP")

    def test_find_roblox_exe_from_versions_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            versions = Path(tmp) / "Versions"
            empty_dir = versions / "version-67c8b1dedbb74fed"
            old_dir = versions / "version-old111"
            new_dir = versions / "version-new222"
            empty_dir.mkdir(parents=True)
            old_dir.mkdir(parents=True)
            new_dir.mkdir(parents=True)

            old_exe = old_dir / "RobloxPlayerBeta.exe"
            new_exe = new_dir / "RobloxPlayerBeta.exe"
            old_exe.write_bytes(b"old")
            new_exe.write_bytes(b"new")
            os.utime(old_exe, (1000, 1000))
            os.utime(new_exe, (2000, 2000))

            found = find_roblox_player_exe([versions], check_registry=False)
            self.assertEqual(found, new_exe)

    def test_launch_uri_prefers_direct_exe_over_startfile(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            ver_dir = Path(tmp) / "version-test"
            ver_dir.mkdir(parents=True)
            fake_exe = ver_dir / "RobloxPlayerBeta.exe"
            fake_exe.write_bytes(b"exe")

            popen_calls: list[tuple[list[str], str | None]] = []
            startfile_calls: list[str] = []
            uri = "roblox://experiences/start?placeId=8304191830"

            launch_roblox_uri(
                uri,
                exe_finder=lambda: fake_exe,
                popen_fn=lambda args, cwd=None: popen_calls.append((list(args), cwd)),
                startfile_fn=lambda u: startfile_calls.append(u),
            )
            self.assertEqual(popen_calls, [([str(fake_exe), uri], str(ver_dir))])
            self.assertEqual(startfile_calls, [])

            launch_roblox_uri(
                uri,
                exe_finder=lambda: None,
                popen_fn=lambda args, cwd=None: popen_calls.append((list(args), cwd)),
                startfile_fn=lambda u: startfile_calls.append(u),
            )
            self.assertEqual(startfile_calls, [uri])

    def test_rejoin_now_sets_cooldown_preventing_duplicate_step(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            launches: list[str] = []

            ctrl = WatchdogController(
                {"place_id": "8304191830", "relaunch_cooldown_sec": 45},
                log_dir=Path(tmp),
                get_pids_fn=lambda: [],
                kill_fn=lambda: (True, ""),
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: True,
                clock_fn=clock,
                post_kill_delay_sec=0.0,
            )

            snap1 = ctrl.rejoin_now("Manual Rejoin")
            self.assertEqual(snap1.status, "LAUNCHING")
            self.assertEqual(len(launches), 1)

            clock.advance(1.0)
            snap2 = ctrl.step()
            self.assertEqual(snap2.status, "COOLDOWN")
            self.assertEqual(len(launches), 1)


class _FakeHTTPResponse:
    def __init__(self, body: bytes, headers: dict[str, str] | None = None, status: int = 200) -> None:
        self._body = body
        self.headers = headers or {}
        self.status = status

    def read(self) -> bytes:
        return self._body

    def __enter__(self) -> _FakeHTTPResponse:
        return self

    def __exit__(self, *_args: object) -> None:
        return None


class MultiAccountTests(unittest.TestCase):
    def test_cookie_normalization_and_uri_redaction(self) -> None:
        raw = '  Cookie: .ROBLOSECURITY=_|WARNING:-DO-NOT-SHARE-THIS.|_ABC123XYZ; Path=/; HttpOnly  '
        self.assertEqual(normalize_cookie(raw), "_|WARNING:-DO-NOT-SHARE-THIS.|_ABC123XYZ")
        self.assertEqual(normalize_cookie('"_SECRET_VAL_"'), "_SECRET_VAL_")

        uri = (
            "roblox-player:1+launchmode:play+gameinfo:SUPER_SECRET_TICKET_999"
            "+launchtime:12345+placelauncherurl:https%3A%2F%2Fassetgame.roblox.com"
        )
        redacted = redact_launch_uri(uri)
        self.assertNotIn("SUPER_SECRET_TICKET_999", redacted)
        self.assertIn("gameinfo:<REDACTED>", redacted)

    def test_dpapi_encrypt_decrypt_roundtrip_and_no_plaintext_on_disk(self) -> None:
        secret = "_|WARNING:-DO-NOT-SHARE-THIS.|_TEST_COOKIE_VALUE_987654321"
        token = protect_secret(secret)
        self.assertTrue(token.startswith("dpapi:"))
        self.assertNotIn(secret, token)
        self.assertEqual(unprotect_secret(token), secret)

        with tempfile.TemporaryDirectory() as tmp:
            acc_path = Path(tmp) / "accounts.json"
            store = AccountStore(acc_path)
            enc = store.encrypt_cookie(f".ROBLOSECURITY={secret};")
            prof = AccountProfile(
                account_id="acc1",
                alias="Main",
                username="PlayerOne",
                display_name="Player One",
                user_id="12345678",
                enabled=True,
                encrypted_cookie=enc,
            )
            store.save([prof])

            raw_disk = acc_path.read_text(encoding="utf-8")
            self.assertNotIn(secret, raw_disk)

            loaded = store.load()
            self.assertEqual(len(loaded), 1)
            self.assertEqual(loaded[0].username, "PlayerOne")
            self.assertEqual(store.decrypt_cookie(loaded[0]), secret)

    def test_multi_instance_guard_acquire_shared_release(self) -> None:
        mutex_name = f"ROBLOX_TEST_MUTEX_{uuid.uuid4().hex}"
        g1 = MultiInstanceGuard(mutex_name=mutex_name)
        g2 = MultiInstanceGuard(mutex_name=mutex_name)
        try:
            st1, _ = g1.acquire()
            self.assertEqual(st1, "ACTIVE")
            st2, _ = g2.acquire()
            self.assertEqual(st2, "SHARED")
        finally:
            g2.release()
            g1.release()
        self.assertEqual(g1.status, "DISABLED")
        self.assertEqual(g2.status, "DISABLED")

    def test_auth_client_csrf_retry_and_auth_error(self) -> None:
        calls: list[tuple[str, str, str]] = []

        def fake_opener(req, timeout=10.0):
            url = req.full_url
            csrf = req.headers.get("X-csrf-token", "") or req.headers.get("X-CSRF-TOKEN", "")
            cookie_hdr = req.headers.get("Cookie", "")
            calls.append((url, csrf, cookie_hdr))

            if "badcookie" in cookie_hdr:
                raise urllib.error.HTTPError(url, 401, "Unauthorized", {}, io.BytesIO(b""))

            if "users/authenticated" in url:
                body = json.dumps({"id": 555001, "name": "FarmAlt1", "displayName": "Farm Alt 1"}).encode("utf-8")
                return _FakeHTTPResponse(body)

            if "authentication-ticket" in url:
                if not csrf:
                    raise urllib.error.HTTPError(
                        url,
                        403,
                        "Token Validation Failed",
                        {"x-csrf-token": "CSRF_TOKEN_ABC"},
                        io.BytesIO(b""),
                    )
                return _FakeHTTPResponse(b"", headers={"rbx-authentication-ticket": "TICKET_XYZ_777"})

            if "resolve-link" in url:
                body = json.dumps({"privateServerInviteData": {"placeId": 8304191830, "linkCode": "99887766"}}).encode(
                    "utf-8"
                )
                return _FakeHTTPResponse(body)

            raise AssertionError(f"Unexpected URL: {url}")

        client = RobloxAuthClient(opener=fake_opener)
        user = client.fetch_authenticated_user("goodcookie")
        self.assertEqual(user["id"], "555001")
        self.assertEqual(user["name"], "FarmAlt1")

        ticket = client.fetch_auth_ticket("goodcookie")
        self.assertEqual(ticket, "TICKET_XYZ_777")
        self.assertTrue(any(c[1] == "CSRF_TOKEN_ABC" for c in calls))

        pid, lc = client.resolve_share_link("goodcookie", "shareCode123")
        self.assertEqual((pid, lc), ("8304191830", "99887766"))

        with self.assertRaises(RobloxAuthError):
            client.fetch_auth_ticket("badcookie")

    def test_build_player_protocol_uri_public_private_and_job(self) -> None:
        uri_pub, btid1 = build_player_protocol_uri(
            "8304191830",
            "TKT1",
            browser_tracker_id="1234567890123",
            launch_time_ms=1700000000000,
        )
        self.assertEqual(btid1, "1234567890123")
        self.assertIn("gameinfo:TKT1+launchtime:1700000000000", uri_pub)
        self.assertIn("browsertrackerid:1234567890123", uri_pub)
        pl_pub = urllib.parse.unquote(uri_pub.split("placelauncherurl:", 1)[1].split("+browsertrackerid:", 1)[0])
        self.assertIn("request=RequestGame", pl_pub)
        self.assertIn("placeId=8304191830", pl_pub)

        uri_priv, _ = build_player_protocol_uri(
            "8304191830",
            "TKT2",
            private_server_url="https://www.roblox.com/games/8304191830/AA?privateServerLinkCode=55443322",
            browser_tracker_id="9876543210123",
            launch_time_ms=1700000000001,
        )
        pl_priv = urllib.parse.unquote(uri_priv.split("placelauncherurl:", 1)[1].split("+browsertrackerid:", 1)[0])
        self.assertIn("request=RequestPrivateGame", pl_priv)
        self.assertIn("linkCode=55443322", pl_priv)

        uri_job, _ = build_player_protocol_uri(
            "8304191830",
            "TKT3",
            job_id="job-uuid-1234",
            browser_tracker_id="1111111111111",
            launch_time_ms=1700000000002,
        )
        pl_job = urllib.parse.unquote(uri_job.split("placelauncherurl:", 1)[1].split("+browsertrackerid:", 1)[0])
        self.assertIn("request=RequestGameJob", pl_job)
        self.assertIn("gameId=job-uuid-1234", pl_job)

    def test_log_metadata_uses_engine_to_native_rbxuid_not_stale_native_to_engine(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_path = Path(tmp) / "0.749.0.7491426_20261207T191216Z_Player_25D36_last.log"
            log_path.write_text(
                "2026-12-07T19:12:17.865Z,1.865,26e8,6 [FLog::LogWin32BTId] LogWin32BTId, App, cookie Native => Engine set RBXEventTrackerV2 as CreateDate=12/07/2026 13:12:05&rbxuid=11926789777&browserid=2890008825768\n"
                "2026-12-07T19:12:17.881Z,1.881,26e8,6,Warning [FLog::LogWin32BTId] LogWin32BTId, App, web launch, websiteBTId is 8885272184400\n"
                "2026-12-07T19:12:17.885Z,1.885,26e8,6,Warning [FLog::AppRemoteCheckStarterModule] BTID is overriden to 8885272184400.\n"
                "2026-12-07T19:12:18.143Z,2.143,0918,6 [FLog::LogWin32BTId] LogWin32BTId, App, cookie Engine => Native set RBXEventTrackerV2 as CreateDate=12/07/2026 13:12:18&rbxuid=&browserid=8885272184400\n"
                "2026-12-07T19:12:19.948Z,3.948,26e8,6 [FLog::LogWin32BTId] LogWin32BTId, App, cookie Engine => Native set RBXEventTrackerV2 as CreateDate=12/07/2026 13:12:19&rbxuid=1222580425&browserid=8885272184400\n",
                encoding="utf-8",
            )
            meta = scan_roblox_log_metadata(log_path)
            self.assertEqual(meta.btid, "8885272184400")
            self.assertEqual(meta.rbxuid, "1222580425")
            self.assertFalse(meta.is_tray)
            self.assertIsNotNone(meta.created_utc)

    def test_multi_watchdog_staggered_launch_and_isolated_pid_rejoin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp)
            clock = FakeClock(start=100.0)
            wall = {"t": 1700000000.0}
            live_pids: list[int] = []
            kills: list[int] = []
            launches: list[tuple[str, int]] = []
            next_pid = {"val": 5000}

            acc1 = AccountProfile(account_id="a1", alias="Main", username="UserOne", user_id="1001", encrypted_cookie="enc1")
            acc2 = AccountProfile(account_id="a2", alias="Alt", username="UserTwo", user_id="1002", encrypted_cookie="enc2")

            class FakeAuth:
                def fetch_auth_ticket(self, cookie: str) -> str:
                    return f"TKT_{cookie}"

                def resolve_share_link(self, cookie: str, code: str) -> tuple[str, str]:
                    return "", ""

            def fake_launch(uri: str) -> int:
                pid = next_pid["val"]
                next_pid["val"] += 1
                live_pids.append(pid)
                launches.append((uri, pid))
                btid = uri.split("browsertrackerid:", 1)[1].split("+", 1)[0]
                uid = "1001" if "TKT_ck_a1" in uri else "1002"
                log_file = log_dir / f"0.749.0_20261207T19000{len(launches)}Z_Player_{pid}_last.log"
                log_file.write_text(
                    f"[FLog::LogWin32BTId] websiteBTId is {btid}\n"
                    f"[FLog::LogWin32BTId] cookie Engine => Native set RBXEventTrackerV2 as rbxuid={uid}&browserid={btid}\n"
                    "! Joining game 'g' place 8304191830 at 1.2.3.4\n"
                    "[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                    encoding="utf-8",
                )
                return pid

            def fake_kill(pid: int) -> tuple[bool, str]:
                kills.append(pid)
                if pid in live_pids:
                    live_pids.remove(pid)
                return True, ""

            guard = MultiInstanceGuard(mutex_name=f"ROBLOX_TEST_{uuid.uuid4().hex}")
            try:
                ctrl = MultiWatchdogController(
                    {
                        "place_id": "8304191830",
                        "disconnect_grace_sec": 10,
                        "relaunch_cooldown_sec": 30,
                        "launch_stagger_sec": 8,
                    },
                    [acc1, acc2],
                    auth_client=FakeAuth(),  # type: ignore[arg-type]
                    cookie_getter=lambda p: f"ck_{p.account_id}",
                    multi_guard=guard,
                    log_dir=log_dir,
                    get_pids_fn=lambda: list(live_pids),
                    kill_pid_fn=fake_kill,
                    launch_protocol_fn=fake_launch,
                    internet_fn=lambda: True,
                    clock_fn=clock,
                    wall_clock_fn=lambda: wall["t"],
                    post_kill_delay_sec=0.0,
                )

                # Tick 1: acc1 launches (PID 5000), acc2 waits in QUEUED due to 8s launch stagger
                snap = ctrl.step()
                self.assertEqual([a.status for a in snap.accounts], ["LAUNCHING", "QUEUED"])
                self.assertEqual(len(launches), 1)

                # Advance 9s (> 8s stagger): acc1 attaches log -> IN_GAME; acc2 launches (PID 5001)
                clock.advance(9.0)
                wall["t"] += 9.0
                snap = ctrl.step()
                self.assertEqual(snap.accounts[0].status, "IN_GAME")
                self.assertEqual(snap.accounts[1].status, "LAUNCHING")
                self.assertEqual(len(launches), 2)

                # Next tick: both IN_GAME
                clock.advance(3.0)
                snap = ctrl.step()
                self.assertEqual([a.status for a in snap.accounts], ["IN_GAME", "IN_GAME"])
                self.assertEqual(snap.overall_status, "IN_GAME")

                # Disconnect ONLY acc1's log
                acc1_log = log_dir / snap.accounts[0].log_file
                with open(acc1_log, "a", encoding="utf-8") as fh:
                    fh.write("[FLog::Network] Sending disconnect with reason: 277\n")

                snap = ctrl.step()
                self.assertEqual(snap.accounts[0].status, "DISCONNECTED")
                self.assertEqual(snap.accounts[1].status, "IN_GAME")

                # Advance past disconnect_grace_sec (10s) -> kills ONLY PID 5000, relaunches ONLY acc1 (PID 5002)
                clock.advance(25.0)
                wall["t"] += 25.0
                snap = ctrl.step()
                self.assertEqual(kills, [5000])
                self.assertEqual(snap.accounts[0].pid, 5002)
                self.assertEqual(snap.accounts[0].status, "LAUNCHING")
                self.assertEqual(snap.accounts[1].pid, 5001)
                self.assertEqual(snap.accounts[1].status, "IN_GAME")
                self.assertIn(5001, live_pids)

                # Subsequent tick: acc1 binds new log (5002) and NEVER re-reads retired disconnected log
                clock.advance(3.0)
                snap = ctrl.step()
                self.assertEqual([a.status for a in snap.accounts], ["IN_GAME", "IN_GAME"])
                self.assertNotEqual(snap.accounts[0].log_file, acc1_log.name)
            finally:
                guard.release()

    def test_multi_watchdog_tray_only_kills_only_affected_account(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp)
            clock = FakeClock(start=200.0)
            live_pids = [6001, 6002]
            vis_pids = [6001, 6002]
            kills: list[int] = []
            launches: list[int] = []

            (log_dir / "0.749.0_20261207T190001Z_Player_1_last.log").write_text(
                "[FLog::LogWin32BTId] cookie Engine => Native set RBXEventTrackerV2 as rbxuid=2001\n"
                "! Joining game 'a' place 8304191830 at 1.2.3.4\n"
                "[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                encoding="utf-8",
            )
            (log_dir / "0.749.0_20261207T190002Z_Player_2_last.log").write_text(
                "[FLog::LogWin32BTId] cookie Engine => Native set RBXEventTrackerV2 as rbxuid=2002\n"
                "! Joining game 'b' place 8304191830 at 1.2.3.4\n"
                "[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                encoding="utf-8",
            )

            acc1 = AccountProfile(account_id="a1", username="U1", user_id="2001", encrypted_cookie="e1")
            acc2 = AccountProfile(account_id="a2", username="U2", user_id="2002", encrypted_cookie="e2")

            class FakeAuth:
                def fetch_auth_ticket(self, cookie: str) -> str:
                    return f"TKT_{cookie}"

                def resolve_share_link(self, cookie: str, code: str) -> tuple[str, str]:
                    return "", ""

            def fake_kill(pid: int) -> tuple[bool, str]:
                kills.append(pid)
                if pid in live_pids:
                    live_pids.remove(pid)
                if pid in vis_pids:
                    vis_pids.remove(pid)
                return True, ""

            def fake_launch(_uri: str) -> int:
                live_pids.append(6003)
                vis_pids.append(6003)
                launches.append(6003)
                return 6003

            guard = MultiInstanceGuard(mutex_name=f"ROBLOX_TEST_{uuid.uuid4().hex}")
            try:
                ctrl = MultiWatchdogController(
                    {"place_id": "8304191830", "tray_grace_sec": 5},
                    [acc1, acc2],
                    auth_client=FakeAuth(),  # type: ignore[arg-type]
                    cookie_getter=lambda p: p.account_id,
                    multi_guard=guard,
                    log_dir=log_dir,
                    get_pids_fn=lambda: list(live_pids),
                    get_visible_pids_fn=lambda _: list(vis_pids),
                    kill_pid_fn=fake_kill,
                    launch_protocol_fn=fake_launch,
                    internet_fn=lambda: True,
                    clock_fn=clock,
                    post_kill_delay_sec=0.0,
                )

                snap = ctrl.step()
                self.assertEqual([a.status for a in snap.accounts], ["IN_GAME", "IN_GAME"])

                # Hide ONLY acc2's window (simulating tray-only hang)
                vis_pids.remove(6002)
                snap = ctrl.step()
                self.assertEqual(snap.accounts[0].status, "IN_GAME")
                self.assertEqual(snap.accounts[1].status, "TRAY_ONLY")

                clock.advance(6.0)
                snap = ctrl.step()
                self.assertEqual(kills, [6002])
                self.assertEqual(launches, [6003])
                self.assertEqual(snap.accounts[0].status, "IN_GAME")
                self.assertEqual(snap.accounts[1].pid, 6003)
            finally:
                guard.release()

    def test_multi_watchdog_auth_error_isolates_bad_cookie_account(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock(start=300.0)
            live_pids: list[int] = []
            launches: list[str] = []

            acc_bad = AccountProfile(account_id="bad", username="ExpiredUser", user_id="3001", encrypted_cookie="e_bad")
            acc_good = AccountProfile(account_id="good", username="GoodUser", user_id="3002", encrypted_cookie="e_good")

            class FakeAuth:
                def fetch_auth_ticket(self, cookie: str) -> str:
                    if cookie == "ck_bad":
                        raise RobloxAuthError("Cookie expired (HTTP 401)")
                    return "GOOD_TICKET"

                def resolve_share_link(self, cookie: str, code: str) -> tuple[str, str]:
                    return "", ""

            guard = MultiInstanceGuard(mutex_name=f"ROBLOX_TEST_{uuid.uuid4().hex}")
            try:
                ctrl = MultiWatchdogController(
                    {"place_id": "8304191830", "launch_stagger_sec": 0},
                    [acc_bad, acc_good],
                    auth_client=FakeAuth(),  # type: ignore[arg-type]
                    cookie_getter=lambda p: f"ck_{p.account_id}",
                    multi_guard=guard,
                    log_dir=Path(tmp),
                    get_pids_fn=lambda: list(live_pids),
                    kill_pid_fn=lambda _p: (True, ""),
                    launch_protocol_fn=lambda uri: (launches.append(uri), live_pids.append(7001), 7001)[2],
                    internet_fn=lambda: True,
                    clock_fn=clock,
                    post_kill_delay_sec=0.0,
                )

                snap = ctrl.step()
                self.assertEqual(snap.accounts[0].status, "AUTH_ERROR")
                self.assertEqual(snap.accounts[1].status, "LAUNCHING")
                self.assertEqual(len(launches), 1)
                self.assertIn("GOOD_TICKET", launches[0])
            finally:
                guard.release()

    def test_multi_watchdog_attaches_to_existing_running_processes_by_rbxuid(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp)
            # Timestamps in filename: 19:00:00Z = 1796670000? Let's compute exact epoch for test!
            log_a = log_dir / "0.749.0_20261207T191000Z_Player_A_last.log"
            log_b = log_dir / "0.749.0_20261207T191200Z_Player_B_last.log"
            log_a.write_text(
                "[FLog::LogWin32BTId] cookie Engine => Native set RBXEventTrackerV2 as rbxuid=4001\n"
                "! Joining game 'x' place 8304191830 at 1.2.3.4\n"
                "[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                encoding="utf-8",
            )
            log_b.write_text(
                "[FLog::LogWin32BTId] cookie Engine => Native set RBXEventTrackerV2 as rbxuid=4002\n"
                "! Joining game 'y' place 14229762361 at 1.2.3.4\n"
                "[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                encoding="utf-8",
            )
            ts_a = scan_roblox_log_metadata(log_a).created_utc
            ts_b = scan_roblox_log_metadata(log_b).created_utc
            assert ts_a is not None and ts_b is not None

            # Deliberately reverse PID order vs account order to verify creation-time matching!
            pid_ctimes = {8002: ts_b + 1.0, 8001: ts_a + 1.0}
            acc1 = AccountProfile(account_id="a1", username="First", user_id="4001", encrypted_cookie="e1")
            acc2 = AccountProfile(account_id="a2", username="Second", user_id="4002", encrypted_cookie="e2")

            guard = MultiInstanceGuard(mutex_name=f"ROBLOX_TEST_{uuid.uuid4().hex}")
            try:
                ctrl = MultiWatchdogController(
                    {"place_id": "8304191830"},
                    [acc1, acc2],
                    cookie_getter=lambda p: p.account_id,
                    multi_guard=guard,
                    log_dir=log_dir,
                    get_pids_fn=lambda: [8002, 8001],
                    get_pid_ctime_fn=lambda pid: pid_ctimes.get(pid),
                )
                snap = ctrl.inspect_snapshot()
                self.assertEqual(snap.accounts[0].pid, 8001)
                self.assertEqual(snap.accounts[0].log_file, log_a.name)
                self.assertEqual(snap.accounts[0].place_id, "8304191830")
                self.assertEqual(snap.accounts[1].pid, 8002)
                self.assertEqual(snap.accounts[1].log_file, log_b.name)
                self.assertEqual(snap.accounts[1].place_id, "14229762361")
            finally:
                guard.release()

    def test_gui_smoke_multi_and_single_modes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            cfg_path = tmp_dir / "config.json"
            acc_path = tmp_dir / "accounts.json"
            save_config(cfg_path, {"place_id": "8304191830", "auto_start_watchdog": False})

            # Single-account fallback mode (empty accounts.json)
            root_single = app_mod.build_app(
                start_mainloop=False,
                autostart=False,
                config_path=cfg_path,
                accounts_path=acc_path,
            )
            try:
                root_single.update_idletasks()
            finally:
                root_single.destroy()

            # Multi-account mode (2 accounts in accounts.json)
            store = AccountStore(acc_path)
            store.save(
                [
                    AccountProfile(
                        account_id="m1",
                        alias="Main",
                        username="MainAcc",
                        user_id="9001",
                        encrypted_cookie=store.encrypt_cookie("cookie1"),
                    ),
                    AccountProfile(
                        account_id="m2",
                        alias="Alt",
                        username="AltAcc",
                        user_id="9002",
                        encrypted_cookie=store.encrypt_cookie("cookie2"),
                    ),
                ]
            )
            root_multi = app_mod.build_app(
                start_mainloop=False,
                autostart=False,
                config_path=cfg_path,
                accounts_path=acc_path,
            )
            try:
                root_multi.update_idletasks()
            finally:
                root_multi.destroy()

    def test_quick_login_create_poll_exchange_and_multi_set_cookie(self) -> None:
        poll_seq = iter(
            [
                {"status": "Created", "accountName": None, "expirationTime": "2026-12-08T12:00:00Z"},
                {"status": "UserLinked", "accountName": "QuickUser", "expirationTime": "2026-12-08T12:00:00Z"},
                {"status": "Validated", "accountName": "QuickUser", "expirationTime": "2026-12-08T12:00:00Z"},
            ]
        )
        seen_calls: list[tuple[str, str, dict]] = []

        def fake_opener(req, timeout=10.0):
            url = req.full_url
            csrf = req.headers.get("X-csrf-token", "") or req.headers.get("X-CSRF-TOKEN", "")
            payload = json.loads(req.data.decode("utf-8")) if req.data else {}
            seen_calls.append((url, csrf, payload))

            if not csrf:
                raise urllib.error.HTTPError(
                    url,
                    403,
                    "XSRF token invalid",
                    {"x-csrf-token": "QL_CSRF_999"},
                    io.BytesIO(b""),
                )

            if url.endswith("/v1/login/create"):
                body = json.dumps(
                    {
                        "code": "ABC123",
                        "privateKey": "priv-key-xyz",
                        "status": "Created",
                        "expirationTime": "2026-12-08T12:00:00Z",
                    }
                ).encode("utf-8")
                return _FakeHTTPResponse(body)

            if url.endswith("/v1/login/status"):
                return _FakeHTTPResponse(json.dumps(next(poll_seq)).encode("utf-8"))

            if url.endswith("/v1/login/cancel"):
                return _FakeHTTPResponse(b"{}")

            if url.endswith("/v2/login"):
                hdrs = Message()
                hdrs.add_header("Set-Cookie", "RBXEventTrackerV2=abc; Path=/")
                hdrs.add_header("Set-Cookie", "GuestData=UserID=-1; Path=/")
                hdrs.add_header(
                    "Set-Cookie",
                    ".ROBLOSECURITY=_|WARNING:-DO-NOT-SHARE-THIS.|_QUICK_LOGIN_SECRET; Path=/; HttpOnly",
                )
                body = json.dumps(
                    {"user": {"id": 777123, "name": "QuickUser", "displayName": "Quick User"}}
                ).encode("utf-8")
                return _FakeHTTPResponse(body, headers=hdrs)  # type: ignore[arg-type]

            raise AssertionError(f"Unexpected URL: {url}")

        client = RobloxAuthClient(opener=fake_opener)
        sess = client.create_quick_login()
        self.assertEqual(sess.code, "ABC123")
        self.assertEqual(sess.private_key, "priv-key-xyz")

        st1 = client.poll_quick_login_status(sess.code, sess.private_key)
        st2 = client.poll_quick_login_status(sess.code, sess.private_key)
        st3 = client.poll_quick_login_status(sess.code, sess.private_key)
        self.assertEqual(st1["status"], "Created")
        self.assertEqual((st2["status"], st2["accountName"]), ("UserLinked", "QuickUser"))
        self.assertEqual(st3["status"], "Validated")

        cookie, user = client.exchange_quick_login(sess.code, sess.private_key)
        self.assertEqual(cookie, "_|WARNING:-DO-NOT-SHARE-THIS.|_QUICK_LOGIN_SECRET")
        self.assertEqual(user, {"id": "777123", "name": "QuickUser", "displayName": "Quick User"})

        client.cancel_quick_login(sess.code, sess.private_key)
        cancel_calls = [c for c in seen_calls if c[0].endswith("/v1/login/cancel") and c[1] == "QL_CSRF_999"]
        self.assertEqual(len(cancel_calls), 1)
        self.assertEqual(cancel_calls[0][2], {"code": "ABC123", "privateKey": "priv-key-xyz"})


class WebServerApiTests(unittest.TestCase):
    def _req(self, url: str, *, method: str = "GET", body: dict | None = None, token: str = "") -> tuple[int, dict]:
        headers = {}
        data = None
        if token:
            headers["X-App-Token"] = token
        if body is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body).encode("utf-8")
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(req, timeout=5) as resp:
                raw = resp.read().decode("utf-8")
                return resp.status, (json.loads(raw) if raw else {})
        except urllib.error.HTTPError as exc:
            raw = exc.read().decode("utf-8")
            return exc.code, (json.loads(raw) if raw else {})

    def test_web_server_state_csrf_accounts_quick_login_and_settings(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            cfg_path = tmp_dir / "config.json"
            acc_path = tmp_dir / "accounts.json"
            save_config(cfg_path, {"place_id": "8304191830"})

            launches: list[str] = []
            live_pids: list[int] = []
            guard = MultiInstanceGuard(mutex_name=f"ROBLOX_TEST_WEB_{uuid.uuid4().hex}")

            class FakeAuth:
                def __init__(self) -> None:
                    self._poll_count = 0

                def fetch_authenticated_user(self, cookie: str) -> dict[str, str]:
                    if "bad" in cookie:
                        raise RobloxAuthError("Invalid cookie")
                    return {"id": "777001", "name": "MockMain", "displayName": "Mock Main"}

                def fetch_auth_ticket(self, _cookie: str) -> str:
                    return "MOCK_TICKET_1"

                def resolve_share_link(self, _cookie: str, _code: str) -> tuple[str, str]:
                    return "", ""

                def fetch_avatar_headshots(self, _uids: list[str]) -> dict[str, str]:
                    return {}

                def create_quick_login(self) -> QuickLoginSession:
                    return QuickLoginSession(code="QWE123", private_key="pk-secret")

                def poll_quick_login_status(self, _code: str, _pk: str) -> dict[str, str]:
                    self._poll_count += 1
                    if self._poll_count == 1:
                        return {"status": "UserLinked", "accountName": "QuickMock", "expirationTime": ""}
                    return {"status": "Validated", "accountName": "QuickMock", "expirationTime": ""}

                def exchange_quick_login(self, _code: str, _pk: str) -> tuple[str, dict[str, str]]:
                    return "QUICK_COOKIE_SECRET", {"id": "777002", "name": "QuickMock", "displayName": "Quick Mock"}

                def cancel_quick_login(self, _code: str, _pk: str) -> None:
                    return None

            auth = FakeAuth()
            store = AccountStore(acc_path)
            multi_ctrl = MultiWatchdogController(
                load_config(cfg_path),
                [],
                auth_client=auth,  # type: ignore[arg-type]
                cookie_getter=store.decrypt_cookie,
                multi_guard=guard,
                log_dir=tmp_dir,
                get_pids_fn=lambda: list(live_pids),
                kill_pid_fn=lambda _p: (True, ""),
                launch_protocol_fn=lambda uri: (launches.append(uri), live_pids.append(9101), 9101)[2],
                internet_fn=lambda: True,
                post_kill_delay_sec=0.0,
            )
            single_ctrl = WatchdogController(
                load_config(cfg_path),
                log_dir=tmp_dir,
                get_pids_fn=lambda: list(live_pids),
                kill_fn=lambda: (True, ""),
                launch_fn=lambda uri: launches.append(uri),
                internet_fn=lambda: True,
                post_kill_delay_sec=0.0,
            )

            srv = WatchdogWebServer(
                config_path=cfg_path,
                accounts_path=acc_path,
                auth_client=auth,  # type: ignore[arg-type]
                multi_guard=guard,
                single_ctrl=single_ctrl,
                multi_ctrl=multi_ctrl,
                fetch_avatars=False,
            )
            url = srv.start_http()
            try:
                # 1. Mutation without X-App-Token is rejected (403)
                code, _ = self._req(f"{url}api/settings", method="POST", body={"place_id": "8304191830"})
                self.assertEqual(code, 403)

                # 2. Initial state is single mode with no cookie leakage
                code, st = self._req(f"{url}api/state")
                self.assertEqual(code, 200)
                self.assertEqual(st["mode"], "single")
                self.assertNotIn("encrypted_cookie", json.dumps(st))

                # 3. Add account via cookie -> switches to multi mode & encrypts on disk
                code, res = self._req(
                    f"{url}api/accounts",
                    method="POST",
                    token=srv.api_token,
                    body={"alias": "Main", "cookie": "good_cookie_secret"},
                )
                self.assertEqual(code, 200)
                self.assertEqual(res["state"]["mode"], "multi")
                self.assertEqual(len(res["state"]["accounts"]), 1)
                self.assertNotIn("good_cookie_secret", acc_path.read_text(encoding="utf-8"))
                self.assertNotIn("good_cookie_secret", json.dumps(res))
                acc1_id = res["account_id"]

                # 4. Quick Login flow -> start + poll -> saves second account
                code, ql_start = self._req(f"{url}api/quick-login/start", method="POST", token=srv.api_token, body={})
                self.assertEqual(code, 200)
                self.assertEqual(ql_start["code"], "QWE123")
                sid = ql_start["session_id"]

                code, p1 = self._req(
                    f"{url}api/quick-login/poll",
                    method="POST",
                    token=srv.api_token,
                    body={"session_id": sid, "alias": "AltQL"},
                )
                self.assertEqual(code, 200)
                self.assertEqual(p1["status"], "UserLinked")

                code, p2 = self._req(
                    f"{url}api/quick-login/poll",
                    method="POST",
                    token=srv.api_token,
                    body={"session_id": sid, "alias": "AltQL"},
                )
                self.assertEqual(code, 200)
                self.assertEqual(p2["status"], "Saved")
                self.assertEqual(len(p2["state"]["accounts"]), 2)
                self.assertNotIn("QUICK_COOKIE_SECRET", acc_path.read_text(encoding="utf-8"))

                # 5. parse_target_override + launch-selected
                self.assertEqual(
                    parse_target_override("https://www.roblox.com/games/14229762361/Match?privateServerLinkCode=VIP99999"),
                    ("14229762361", "https://www.roblox.com/games/14229762361/Match?privateServerLinkCode=VIP99999"),
                )
                code, _ = self._req(
                    f"{url}api/accounts/launch-selected",
                    method="POST",
                    token=srv.api_token,
                    body={"account_ids": [acc1_id], "target_override": "14229762361"},
                )
                self.assertEqual(code, 202)
                import time

                for _ in range(20):
                    if launches:
                        break
                    time.sleep(0.05)
                self.assertTrue(any("14229762361" in u for u in launches))

                # 6. Watchdog start & stop + settings update
                code, ws = self._req(f"{url}api/watchdog/start", method="POST", token=srv.api_token, body={})
                self.assertEqual(code, 200)
                self.assertTrue(ws["state"]["running"])

                code, ws2 = self._req(f"{url}api/watchdog/stop", method="POST", token=srv.api_token, body={})
                self.assertEqual(code, 200)
                self.assertFalse(ws2["state"]["running"])

                code, cfg_res = self._req(
                    f"{url}api/settings",
                    method="POST",
                    token=srv.api_token,
                    body={"place_id": "8304191830", "disconnect_grace_sec": 18, "launch_stagger_sec": 5},
                )
                self.assertEqual(code, 200)
                self.assertEqual(cfg_res["state"]["config"]["disconnect_grace_sec"], 18)
                self.assertEqual(load_config(cfg_path)["disconnect_grace_sec"], 18)

                # 6b. Kill account disables it & step() does NOT relaunch it while closed
                launches_before_kill = len(launches)
                code, kill_res = self._req(
                    f"{url}api/accounts/{acc1_id}/kill",
                    method="POST",
                    token=srv.api_token,
                    body={},
                )
                self.assertEqual(code, 200)
                acc1_state = next(a for a in kill_res["state"]["accounts"] if a["account_id"] == acc1_id)
                self.assertFalse(acc1_state["enabled"])
                self.assertIsNone(acc1_state["pid"])
                self.assertEqual(acc1_state["status"], "DISABLED")
                # Even if Watchdog evaluates step(), disabled account stays closed
                step_snap = multi_ctrl.step()
                acc1_after_step = next(a for a in step_snap.accounts if a.account_id == acc1_id)
                self.assertEqual(acc1_after_step.status, "DISABLED")
                self.assertEqual(len(launches), launches_before_kill)

                # 6c. PUT move lane & bulk-enabled endpoints
                code, put_res = self._req(
                    f"{url}api/accounts/{acc1_id}",
                    method="PUT",
                    token=srv.api_token,
                    body={"enabled": True},
                )
                self.assertEqual(code, 200)
                self.assertTrue(
                    next(a for a in put_res["state"]["accounts"] if a["account_id"] == acc1_id)["enabled"]
                )

                code, bulk_off = self._req(
                    f"{url}api/accounts/bulk-enabled",
                    method="POST",
                    token=srv.api_token,
                    body={"enabled": False, "kill_if_running": True},
                )
                self.assertEqual(code, 200)
                self.assertTrue(all(not a["enabled"] for a in bulk_off["state"]["accounts"]))

                # 7. Delete account
                code, del_res = self._req(
                    f"{url}api/accounts/{acc1_id}",
                    method="DELETE",
                    token=srv.api_token,
                )
                self.assertEqual(code, 200)
                self.assertEqual(len(del_res["state"]["accounts"]), 1)
            finally:
                srv.stop()


class RainbloxV2Tests(unittest.TestCase):
    def test_fetch_game_info_and_discord_webhook(self) -> None:
        def fake_opener(req, timeout=10.0):
            u = req.full_url
            if "/places/2753915549/universe" in u:
                return _FakeHTTPResponse(json.dumps({"universeId": 994732206}).encode("utf-8"))
            if "games.roblox.com/v1/games" in u:
                return _FakeHTTPResponse(json.dumps({"data": [{"id": 994732206, "name": "Blox Fruits"}]}).encode("utf-8"))
            if "thumbnails.roblox.com/v1/games/icons" in u:
                return _FakeHTTPResponse(
                    json.dumps({"data": [{"state": "Completed", "imageUrl": "https://tr.rbxcdn.com/bf.png"}]}).encode(
                        "utf-8"
                    )
                )
            if "discord.com/api/webhooks/" in u:
                return _FakeHTTPResponse(b"", status=204)
            raise AssertionError(f"Unexpected URL: {u}")

        client = RobloxAuthClient(opener=fake_opener)
        info = client.fetch_game_info("2753915549")
        self.assertEqual(info["name"], "Blox Fruits")
        self.assertEqual(info["universe_id"], "994732206")
        self.assertEqual(info["icon_url"], "https://tr.rbxcdn.com/bf.png")

        ok_bad, _ = send_discord_webhook("https://example.com/hook", "t", "d", opener=fake_opener)
        self.assertFalse(ok_bad)
        ok_good, err = send_discord_webhook(
            "https://discord.com/api/webhooks/123/abc", "Alert", "Body", opener=fake_opener
        )
        self.assertTrue(ok_good, err)

    def test_per_account_games_join_modes_timing_max_retries_and_periodic_restart(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp)
            clock = FakeClock(start=100.0)
            live_pids: list[int] = []
            launches: list[tuple[str, int]] = []
            webhooks: list[tuple[str, str]] = []

            class FakeAuth:
                def fetch_auth_ticket(self, cookie: str) -> str:
                    return f"TKT_{cookie}"

                def resolve_share_link(self, _cookie: str, _code: str) -> tuple[str, str]:
                    return "", ""

            def fake_launch(uri: str) -> int:
                pid = 8100 + len(launches) + 1
                launches.append((uri, pid))
                live_pids.append(pid)
                btid = uri.split("browsertrackerid:", 1)[1].split("+", 1)[0]
                pl = urllib.parse.unquote(uri.split("placelauncherurl:", 1)[1].split("+browsertrackerid:", 1)[0])
                place = pl.split("placeId=", 1)[1].split("&", 1)[0]
                uid = "101" if "TKT_a1" in uri else ("102" if "TKT_a2" in uri else "103")
                log_file = log_dir / f"0.749.0_20261208T12000{len(launches)}Z_Player_{pid}_last.log"
                log_file.write_text(
                    f"[FLog::LogWin32BTId] websiteBTId is {btid}\n"
                    f"[FLog::LogWin32BTId] cookie Engine => Native set RBXEventTrackerV2 as rbxuid={uid}&browserid={btid}\n"
                    f"! Joining game 'g' place {place} at 1.2.3.4\n"
                    "[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                    encoding="utf-8",
                )
                return pid

            def fake_kill(pid: int) -> tuple[bool, str]:
                if pid in live_pids:
                    live_pids.remove(pid)
                return True, ""

            a1 = AccountProfile(
                account_id="a1",
                username="BF_User",
                user_id="101",
                encrypted_cookie="e1",
                game_preset_id="preset_bf",
                join_mode="public",
                disconnect_grace_sec=5,
                relaunch_cooldown_sec=10,
                max_retries=2,
            )
            a2 = AccountProfile(
                account_id="a2",
                username="AA_VIP",
                user_id="102",
                encrypted_cookie="e2",
                place_id="8304191830",
                join_mode="private",
                private_server_url="VIPSECRET123",
                disconnect_grace_sec=20,
                periodic_restart_min=10,
            )
            a3 = AccountProfile(
                account_id="a3",
                username="JobUser",
                user_id="103",
                encrypted_cookie="e3",
                place_id="9999999",
                join_mode="job",
                job_id="job-uuid-abc",
            )

            cfg = {
                "place_id": "8304191830",
                "private_server_url": "GLOBAL_VIP",
                "disconnect_grace_sec": 12,
                "launch_stagger_sec": 0,
                "discord_webhook_url": "https://discord.com/api/webhooks/1/2",
                "game_presets": [
                    {"preset_id": "preset_bf", "name": "Blox Fruits", "place_id": "2753915549", "private_server_url": "PRESET_VIP"}
                ],
            }
            guard = MultiInstanceGuard(mutex_name=f"ROBLOX_V2_{uuid.uuid4().hex}")
            try:
                ctrl = MultiWatchdogController(
                    cfg,
                    [a1, a2, a3],
                    auth_client=FakeAuth(),  # type: ignore[arg-type]
                    cookie_getter=lambda p: p.account_id,
                    multi_guard=guard,
                    log_dir=log_dir,
                    get_pids_fn=lambda: list(live_pids),
                    kill_pid_fn=fake_kill,
                    launch_protocol_fn=fake_launch,
                    internet_fn=lambda: True,
                    webhook_fn=lambda _u, title, desc, _c: webhooks.append((title, desc)),
                    clock_fn=clock,
                    post_kill_delay_sec=0.0,
                )

                # Initial launch: each account uses its own game & join mode
                snap = ctrl.step()
                self.assertEqual(len(launches), 3)
                pls = [urllib.parse.unquote(u.split("placelauncherurl:", 1)[1].split("+browsertrackerid:", 1)[0]) for u, _ in launches]
                self.assertIn("placeId=2753915549", pls[0])
                self.assertIn("request=RequestGame", pls[0])  # public override ignored preset VIP
                self.assertIn("placeId=8304191830", pls[1])
                self.assertIn("linkCode=VIPSECRET123", pls[1])
                self.assertIn("placeId=9999999", pls[2])
                self.assertIn("gameId=job-uuid-abc", pls[2])

                # Next step: all 3 IN_GAME
                clock.advance(2.0)
                snap = ctrl.step()
                self.assertEqual([a.status for a in snap.accounts], ["IN_GAME", "IN_GAME", "IN_GAME"])

                # Disconnect BOTH a1 (grace 5s) and a2 (grace 20s)
                for idx in (0, 1):
                    with open(log_dir / snap.accounts[idx].log_file, "a", encoding="utf-8") as fh:
                        fh.write("[FLog::Network] Sending disconnect with reason: 277\n")

                ctrl.step()
                clock.advance(10.0)
                snap = ctrl.step()
                # a1 relaunched (grace 5s & cooldown 10s elapsed), a2 still DISCONNECTED (grace 20s not elapsed)
                self.assertEqual(snap.accounts[0].status, "LAUNCHING")
                self.assertEqual(snap.accounts[1].status, "DISCONNECTED")

                # Force a1 crash twice more without recovering IN_GAME -> hits max_retries=2 -> auto-pauses DISABLED
                live_pids.remove(snap.accounts[0].pid)  # crash #2 (consecutive_failures was 1 -> triggers 2nd auto relaunch)
                clock.advance(15.0)
                snap = ctrl.step()
                self.assertEqual(snap.accounts[0].status, "LAUNCHING")

                live_pids.remove(snap.accounts[0].pid)  # crash #3 -> consecutive_failures == 2 == max_retries -> DISABLED
                clock.advance(15.0)
                snap = ctrl.step()
                self.assertEqual(snap.accounts[0].status, "DISABLED")
                self.assertFalse(a1.enabled)
                self.assertTrue(any("Auto-Paused" in t for t, _ in webhooks))

                # Reconnect a2 once its 45s default cooldown elapses, then settle into IN_GAME before periodic restart
                clock.advance(5.0)
                ctrl.step()
                clock.advance(2.0)
                snap = ctrl.step()
                self.assertEqual(snap.accounts[1].status, "IN_GAME")
                rejoins_before = snap.accounts[1].rejoin_count
                clock.advance(605.0)
                snap = ctrl.step()
                self.assertEqual(snap.accounts[1].rejoin_count, rejoins_before + 1)
            finally:
                guard.release()

    def test_web_v2_presets_wizard_export_import_and_account_policies(self) -> None:
        helper = WebServerApiTests()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            cfg_path = tmp_dir / "config.json"
            acc_path = tmp_dir / "accounts.json"
            save_config(cfg_path, {"place_id": "8304191830", "setup_completed": False})

            class FakeAuth:
                def fetch_authenticated_user(self, _c: str) -> dict[str, str]:
                    return {"id": "555111", "name": "V2User", "displayName": "V2 User"}

                def fetch_game_info(self, pid: str) -> dict[str, str]:
                    return {"place_id": pid, "universe_id": "994732206", "name": "Blox Fruits", "icon_url": "https://img/bf.png"}

            guard = MultiInstanceGuard(mutex_name=f"ROBLOX_WEB_V2_{uuid.uuid4().hex}")
            srv = WatchdogWebServer(
                config_path=cfg_path,
                accounts_path=acc_path,
                auth_client=FakeAuth(),  # type: ignore[arg-type]
                multi_guard=guard,
                fetch_avatars=False,
            )
            url = srv.start_http()
            try:
                _, st0 = helper._req(f"{url}api/state")
                self.assertTrue(st0["needs_setup"])
                self.assertGreaterEqual(len(st0["monitors"]), 1)

                # Game lookup + preset add
                code, lk = helper._req(
                    f"{url}api/games/lookup",
                    method="POST",
                    token=srv.api_token,
                    body={"input": "https://www.roblox.com/games/2753915549/Blox-Fruits"},
                )
                self.assertEqual(code, 200)
                self.assertEqual(lk["game"]["name"], "Blox Fruits")

                code, pr = helper._req(
                    f"{url}api/games/presets",
                    method="POST",
                    token=srv.api_token,
                    body={"name": "Blox Fruits", "place_id": "2753915549", "preset_id": "preset_bf"},
                )
                self.assertEqual(code, 200)
                self.assertEqual(len(pr["state"]["config"]["game_presets"]), 2)

                # Complete wizard
                code, wz = helper._req(
                    f"{url}api/wizard/complete",
                    method="POST",
                    token=srv.api_token,
                    body={
                        "language": "en",
                        "view_density": "compact",
                        "accent_theme": "violet",
                        "place_id": "2753915549",
                        "game_name": "Blox Fruits",
                    },
                )
                self.assertEqual(code, 200)
                self.assertFalse(wz["state"]["needs_setup"])
                self.assertEqual(wz["state"]["config"]["language"], "en")
                self.assertEqual(wz["state"]["config"]["accent_theme"], "violet")

                # Add account and assign per-account policy + group_tag
                code, acc_res = helper._req(
                    f"{url}api/accounts",
                    method="POST",
                    token=srv.api_token,
                    body={"alias": "Farm1", "cookie": "secret_v2_cookie", "group_tag": "TeamA"},
                )
                self.assertEqual(code, 200)
                acc_id = acc_res["account_id"]

                code, put_res = helper._req(
                    f"{url}api/accounts/{acc_id}",
                    method="PUT",
                    token=srv.api_token,
                    body={
                        "game_preset_id": "preset_bf",
                        "join_mode": "public",
                        "disconnect_grace_sec": 7,
                        "max_retries": 3,
                        "periodic_restart_min": 120,
                        "group_tag": "TeamA",
                    },
                )
                self.assertEqual(code, 200)
                acc_obj = put_res["state"]["accounts"][0]
                self.assertEqual(acc_obj["game_name"], "Blox Fruits")
                self.assertEqual(acc_obj["disconnect_grace_sec"], 7)
                self.assertEqual(acc_obj["max_retries"], 3)
                self.assertEqual(acc_obj["periodic_restart_min"], 120)
                self.assertEqual(acc_obj["group_tag"], "TeamA")

                # Export / Import config (never leaks cookies)
                code, exp = helper._req(f"{url}api/config/export")
                self.assertEqual(code, 200)
                self.assertNotIn("secret_v2_cookie", json.dumps(exp))
                exp["config"]["language"] = "th"
                code, imp = helper._req(
                    f"{url}api/config/import",
                    method="POST",
                    token=srv.api_token,
                    body={"config": exp["config"]},
                )
                self.assertEqual(code, 200)
                self.assertEqual(imp["state"]["config"]["language"], "th")

                # Webhook URL validation
                code, _ = helper._req(
                    f"{url}api/webhook/test",
                    method="POST",
                    token=srv.api_token,
                    body={"webhook_url": "https://invalid.example.com/hook"},
                )
                self.assertEqual(code, 400)
            finally:
                srv.stop()

    def test_shared_cookie_isolation_and_same_account_conflict_fast_recovery(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            # 1. clear_roblox_shared_cookies removes LocalStorage/RobloxCookies.dat
            cookie_file = tmp_dir / "Roblox" / "LocalStorage" / "RobloxCookies.dat"
            cookie_file.parent.mkdir(parents=True, exist_ok=True)
            cookie_file.write_text('{"CookiesVersion":"1","CookiesData":"abc"}', encoding="utf-8")
            self.assertTrue(clear_roblox_shared_cookies(tmp_dir))
            self.assertFalse(cookie_file.exists())
            self.assertFalse(clear_roblox_shared_cookies(tmp_dir))

            # 2. launch_roblox_protocol clears shared cookies for roblox-player: but skips roblox://
            clear_calls: list[str] = []
            spawned: list[list[str]] = []

            class DummyProc:
                pid = 4242

            def fake_clear() -> bool:
                clear_calls.append("cleared")
                return True

            fake_exe = tmp_dir / "RobloxPlayerBeta.exe"
            fake_exe.write_text("", encoding="utf-8")
            launch_roblox_protocol(
                "roblox://experiences/start?placeId=8304191830",
                exe_finder=lambda: fake_exe,
                popen_fn=lambda cmd, cwd=None: (spawned.append(cmd), DummyProc())[1],
                clear_cookies_fn=fake_clear,
            )
            self.assertEqual(len(clear_calls), 0)
            launch_roblox_protocol(
                "roblox-player:1+launchmode:play+gameinfo:TKT",
                exe_finder=lambda: fake_exe,
                popen_fn=lambda cmd, cwd=None: (spawned.append(cmd), DummyProc())[1],
                clear_cookies_fn=fake_clear,
            )
            self.assertEqual(len(clear_calls), 1)
            self.assertEqual(len(spawned), 2)

            # 3. LogStateParser detects 273/276 another-device conflicts even during TELEPORTING
            parser = LogStateParser(now=10.0)
            parser.feed_line("[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000", now=11.0)
            parser.feed_line("UgcExperienceController: doTeleport: joinScriptUrl ...", now=12.0)
            self.assertEqual(parser.info.state, "TELEPORTING")
            parser.feed_line(
                "Client has been disconnected with reason: This game has been disconnected because you have joined a game from another device",
                now=13.0,
            )
            self.assertEqual(parser.info.state, "DISCONNECTED")
            self.assertTrue(parser.info.same_account_conflict)

            parser2 = LogStateParser(now=20.0)
            parser2.feed_line("[FLog::Network] Disconnect reason received: 273", now=21.0)
            self.assertEqual(parser2.info.state, "DISCONNECTED")
            self.assertTrue(parser2.info.same_account_conflict)

            # 4. MultiWatchdogController fast-recovers 273/276 in 3s even with disconnect_grace_sec=20
            #    and clears shared cookies before launch & upon IN_GAME
            log_dir = tmp_dir / "logs"
            log_dir.mkdir(parents=True, exist_ok=True)
            clock = FakeClock(start=100.0)
            live_pids: list[int] = []
            launches: list[tuple[str, int]] = []
            ctrl_clears: list[str] = []

            class FakeAuth:
                def fetch_auth_ticket(self, cookie: str) -> str:
                    return f"TKT_{cookie}"

                def resolve_share_link(self, _cookie: str, _code: str) -> tuple[str, str]:
                    return "", ""

            def fake_launch(uri: str) -> int:
                pid = 9100 + len(launches) + 1
                launches.append((uri, pid))
                live_pids.append(pid)
                btid = uri.split("browsertrackerid:", 1)[1].split("+", 1)[0]
                uid = "201" if "TKT_c1" in uri else "202"
                (log_dir / f"0.749.0_20261208T13000{len(launches)}Z_Player_{pid}_last.log").write_text(
                    f"[FLog::LogWin32BTId] websiteBTId is {btid}\n"
                    f"[FLog::LogWin32BTId] cookie Engine => Native set RBXEventTrackerV2 as rbxuid={uid}&browserid={btid}\n"
                    "! Joining game 'g' place 8304191830 at 1.2.3.4\n"
                    "[DFLog::NetworkClient] Connection accepted from 1.2.3.4|1000\n",
                    encoding="utf-8",
                )
                return pid

            def fake_kill(pid: int) -> tuple[bool, str]:
                if pid in live_pids:
                    live_pids.remove(pid)
                return True, ""

            a1 = AccountProfile(account_id="c1", username="UserOne", user_id="201", encrypted_cookie="e1")
            a2 = AccountProfile(account_id="c2", username="UserTwo", user_id="202", encrypted_cookie="e2")
            cfg = {"place_id": "8304191830", "disconnect_grace_sec": 20, "relaunch_cooldown_sec": 10, "launch_stagger_sec": 0}
            guard = MultiInstanceGuard(mutex_name=f"ROBLOX_C273_{uuid.uuid4().hex}")
            try:
                ctrl = MultiWatchdogController(
                    cfg,
                    [a1, a2],
                    auth_client=FakeAuth(),  # type: ignore[arg-type]
                    cookie_getter=lambda p: p.account_id,
                    multi_guard=guard,
                    log_dir=log_dir,
                    get_pids_fn=lambda: list(live_pids),
                    kill_pid_fn=fake_kill,
                    launch_protocol_fn=fake_launch,
                    clear_cookies_fn=lambda: (ctrl_clears.append("clear"), True)[1],
                    internet_fn=lambda: True,
                    clock_fn=clock,
                    post_kill_delay_sec=0.0,
                )
                ctrl.step()
                self.assertEqual(len(ctrl_clears), 2)  # once before each launch

                clock.advance(2.0)
                snap = ctrl.step()
                self.assertEqual([a.status for a in snap.accounts], ["IN_GAME", "IN_GAME"])
                clears_after_join = len(ctrl_clears)
                self.assertEqual(clears_after_join, 3)  # cleared again when newly IN_GAME

                # Write 273 conflict to a1's log only
                with open(log_dir / snap.accounts[0].log_file, "a", encoding="utf-8") as fh:
                    fh.write("[FLog::Network] Disconnect reason received: 273\n")
                    fh.write(
                        "[FLog::Network] Client has been disconnected with reason: "
                        "Disconnected from game, possibly due to game joined from another device\n"
                    )

                ctrl.step()  # detects 273 at clock=102.0
                # Advance 10s (past cooldown=10 and 3s 273 fast-grace, WELL BELOW disconnect_grace_sec=20)
                clock.advance(10.0)
                snap = ctrl.step()
                self.assertEqual(snap.accounts[0].status, "LAUNCHING")
                self.assertIn("273/276", snap.accounts[0].last_event)
                self.assertEqual(snap.accounts[1].status, "IN_GAME")
                self.assertGreater(len(ctrl_clears), clears_after_join)
            finally:
                guard.release()


if __name__ == "__main__":
    unittest.main()
