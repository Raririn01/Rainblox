"""Playwright end-to-end functional and visual verification for the 2-column drag-and-drop UI."""
from __future__ import annotations

import os
import sys
import tempfile
import time
import uuid
from pathlib import Path

from playwright.sync_api import sync_playwright

from multi_account import AccountProfile, AccountStore, MultiInstanceGuard, QuickLoginSession
from watchdog_core import MultiWatchdogController, WatchdogController, load_config, save_config
from web_server import WatchdogWebServer

ARTIFACT_SCRATCH = Path(os.environ.get("E2E_SCREENSHOT_DIR") or (Path(tempfile.gettempdir()) / "rainblox_e2e"))


def main() -> int:
    ARTIFACT_SCRATCH.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        cfg_path = tmp_dir / "config.json"
        acc_path = tmp_dir / "accounts.json"
        save_config(
            cfg_path,
            {"place_id": "8304191830", "disconnect_grace_sec": 12, "launch_stagger_sec": 0, "check_interval_sec": 1},
        )

        store = AccountStore(acc_path)
        now_ts = time.time() - 7200
        # Put raririn in Inactive (ปิดทำงาน) and raz in Active (ทำงาน)
        acc1 = AccountProfile(
            account_id="acc_raririn",
            alias="raririn",
            username="rainza_main",
            display_name="raririn",
            user_id="1222580425",
            enabled=False,
            place_id="8304191830",
            encrypted_cookie=store.encrypt_cookie("mock_cookie_1"),
            last_used_at=now_ts,
        )
        acc2 = AccountProfile(
            account_id="acc_raz",
            alias="raz",
            username="Agn_alt",
            display_name="raz",
            user_id="11926789777",
            enabled=True,
            place_id="8304191830",
            encrypted_cookie=store.encrypt_cookie("mock_cookie_2"),
            last_used_at=now_ts - 600,
        )
        store.save([acc1, acc2])

        live_pids: list[int] = []
        launches: list[tuple[str, int]] = []
        kills: list[int] = []
        guard = MultiInstanceGuard(mutex_name=f"ROBLOX_E2E_{uuid.uuid4().hex}")

        class FakeAuth:
            def fetch_authenticated_user(self, _cookie: str) -> dict[str, str]:
                return {"id": "99887766", "name": "TestAdded", "displayName": "Test Added"}

            def fetch_auth_ticket(self, _cookie: str) -> str:
                return "E2E_TICKET"

            def resolve_share_link(self, _cookie: str, _code: str) -> tuple[str, str]:
                return "", ""

            def fetch_avatar_headshots(self, _uids: list[str]) -> dict[str, str]:
                return {}

            def create_quick_login(self) -> QuickLoginSession:
                return QuickLoginSession(code="XYZ789", private_key="pk-e2e")

            def poll_quick_login_status(self, _code: str, _pk: str) -> dict[str, str]:
                return {"status": "Created", "accountName": "", "expirationTime": ""}

            def cancel_quick_login(self, _code: str, _pk: str) -> None:
                return None

        def fake_launch(uri: str) -> int:
            pid = 3300 + len(launches) + 1
            launches.append((uri, pid))
            live_pids.append(pid)
            btid = uri.split("browsertrackerid:", 1)[1].split("+", 1)[0]
            log_file = tmp_dir / f"0.749.0_20261208T12000{len(launches)}Z_Player_{pid}_last.log"
            log_file.write_text(
                f"[FLog::LogWin32BTId] websiteBTId is {btid}\n"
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

        auth = FakeAuth()
        multi_ctrl = MultiWatchdogController(
            load_config(cfg_path),
            [acc1, acc2],
            auth_client=auth,  # type: ignore[arg-type]
            cookie_getter=store.decrypt_cookie,
            multi_guard=guard,
            log_dir=tmp_dir,
            get_pids_fn=lambda: list(live_pids),
            kill_pid_fn=fake_kill,
            launch_protocol_fn=fake_launch,
            internet_fn=lambda: True,
            post_kill_delay_sec=0.0,
        )
        single_ctrl = WatchdogController(
            load_config(cfg_path),
            log_dir=tmp_dir,
            get_pids_fn=lambda: list(live_pids),
            kill_fn=lambda: (True, ""),
            launch_fn=lambda uri: launches.append((uri, 9999)),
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
        srv.append_log("Loaded 2 Roblox account(s) • PlaceId 8304191830.")
        url = srv.start_http()

        console_errors: list[str] = []
        page_errors: list[str] = []

        try:
            with sync_playwright() as p:
                browser = p.chromium.launch(headless=True)
                page = browser.new_page(viewport={"width": 1280, "height": 820})
                page.on("console", lambda msg: console_errors.append(msg.text) if msg.type == "error" else None)
                page.on("pageerror", lambda err: page_errors.append(str(err)))

                page.goto(url, wait_until="networkidle")
                page.wait_for_selector(".account-card", timeout=5000)

                # Verify initial split: 1 in Inactive (ปิดทำงาน), 1 in Active (ทำงาน)
                assert page.locator("#zone-inactive .account-card").count() == 1
                assert page.locator("#zone-active .account-card").count() == 1
                assert page.locator("#lane-inactive-count").inner_text().strip() == "1"
                assert page.locator("#lane-active-count").inner_text().strip() == "1"

                # Screenshot 1: Initial 2-Column Split Board
                page.screenshot(path=str(ARTIFACT_SCRATCH / "ui_split_board.png"), full_page=False)

                # Drag card from Inactive -> Active
                page.drag_and_drop("#zone-inactive .account-card", "#zone-active")
                page.wait_for_function(
                    "() => document.querySelectorAll('#zone-active .account-card').length === 2",
                    timeout=5000,
                )
                assert page.locator("#zone-inactive .account-card").count() == 0

                # Turn Auto-Rejoin Watchdog ON -> both active accounts launch
                page.click("#btn-rejoin-toggle")
                page.wait_for_function(
                    "() => document.querySelectorAll('#zone-active .btn-card-stop').length === 2",
                    timeout=6000,
                )

                # Click Close (■ ปิด) on 1st running card while Watchdog is STILL ON ->
                # it MUST move to ปิดทำงาน and STAY closed (not auto-rejoined!)
                launches_before = len(launches)
                page.locator("#zone-active .btn-card-stop").first.click()
                page.wait_for_function(
                    "() => document.querySelectorAll('#zone-inactive .account-card').length === 1",
                    timeout=5000,
                )
                page.wait_for_timeout(1500)  # Let >1 watchdog check cycle pass
                assert page.locator("#zone-inactive .account-card").count() == 1
                assert page.locator("#zone-active .account-card").count() == 1
                assert len(launches) == launches_before, "Closed account was unexpectedly relaunched!"

                # Drag the remaining running card from Active -> Inactive while Watchdog is ON
                page.drag_and_drop("#zone-active .account-card", "#zone-inactive")
                page.wait_for_function(
                    "() => document.querySelectorAll('#zone-inactive .account-card').length === 2",
                    timeout=5000,
                )
                assert page.locator("#zone-active .account-card").count() == 0
                assert len(live_pids) == 0, f"Expected all killed after moving to Inactive, got {live_pids}"

                # Turn Watchdog OFF cleanly
                page.click("#btn-rejoin-toggle")
                page.wait_for_timeout(300)
                assert page.get_attribute("#btn-rejoin-toggle", "aria-pressed") == "false"

                # Test 1-click Launch (▶ เปิด) on an inactive card moves it to Active & launches
                page.locator("#zone-inactive .btn-card-launch").first.click()
                page.wait_for_function(
                    "() => document.querySelectorAll('#zone-active .account-card').length === 1",
                    timeout=5000,
                )

                # Test Search & Clear
                page.fill("#input-search", "raririn")
                assert page.locator(".account-card").count() == 1
                page.click("#btn-clear-search")
                assert page.locator(".account-card").count() == 2

                # Test Add Account Modal (Quick Login + Cookie tab)
                page.click("#btn-add-account")
                page.wait_for_selector("#modal-account:not(.hidden)")
                page.wait_for_function(
                    "() => document.getElementById('ql-code-display').textContent.includes('XYZ')",
                    timeout=5000,
                )
                page.click('[data-acc-tab="cookie"]')
                page.fill("#acc-alias", "AddedByE2E")
                page.fill("#acc-cookie-input", "fake_cookie_value_e2e")
                page.click("#btn-save-cookie")
                page.wait_for_selector("#modal-account", state="hidden", timeout=5000)
                assert page.locator(".account-card").count() == 3

                # Test Settings Drawer + Logs tab
                page.click("#btn-open-settings")
                page.wait_for_selector("#side-drawer:not(.hidden)")
                page.fill("#cfg-disc-grace", "19")
                page.click("#btn-save-settings")
                page.wait_for_timeout(300)
                assert load_config(cfg_path)["disconnect_grace_sec"] == 19
                page.click("#btn-close-drawer")

                # Responsive 820px narrow check (stacks 2 lanes cleanly without horizontal overflow)
                page.set_viewport_size({"width": 820, "height": 900})
                page.wait_for_timeout(150)
                overflow = page.evaluate("() => document.documentElement.scrollWidth > window.innerWidth")
                assert not overflow, "Unexpected horizontal overflow at 820px viewport"

                browser.close()
        finally:
            srv.stop()

        assert not console_errors, f"Console errors detected: {console_errors}"
        assert not page_errors, f"Uncaught page errors detected: {page_errors}"
        print("Playwright Drag-and-Drop E2E passed: 0 console errors, 0 page errors.")
        return 0


if __name__ == "__main__":
    sys.exit(main())
