"""Desktop GUI and CLI entrypoint for Roblox Auto-Rejoin Watchdog (Single & Multi-Account)."""
from __future__ import annotations

import argparse
import ctypes
import dataclasses
import json
import os
import queue
import signal
import subprocess
import sys
import threading
import time
import tkinter as tk
import webbrowser
from datetime import datetime
from pathlib import Path
from tkinter import messagebox, scrolledtext, ttk

from web_server import WatchdogWebServer

from multi_account import (
    QUICK_LOGIN_CONFIRM_URL,
    AccountProfile,
    AccountStore,
    MultiInstanceGuard,
    QuickLoginSession,
    RobloxAuthClient,
    RobloxAuthError,
    RobloxTransientError,
    normalize_cookie,
)
from watchdog_core import (
    DEFAULT_CONFIG,
    DEFAULT_PLACE_ID,
    MultiWatchdogController,
    MultiWatchdogSnapshot,
    WatchdogController,
    WatchdogSnapshot,
    build_launch_uri,
    is_admin,
    load_config,
    save_config,
)

BASE_DIR = Path(__file__).resolve().parent
CONFIG_PATH = BASE_DIR / "config.json"
ACCOUNTS_PATH = BASE_DIR / "accounts.json"
LUAU_PATH = BASE_DIR / "auto_reconnect.lua"

# Color palette (obsidian dark glass theme)
BG_MAIN = "#0F111A"
BG_CARD = "#181B29"
BG_INPUT = "#22263A"
BORDER_CARD = "#2B3048"
ACCENT_PURPLE = "#7C3AED"
ACCENT_PURPLE_HOVER = "#6D28D9"
STATUS_GREEN = "#22C55E"
STATUS_AMBER = "#F59E0B"
STATUS_RED = "#EF4444"
STATUS_GRAY = "#64748B"
TEXT_PRIMARY = "#F1F5F9"
TEXT_MUTED = "#94A3B8"

STATUS_COLORS = {
    "IN_GAME": STATUS_GREEN,
    "ACTIVE": STATUS_GREEN,
    "TELEPORTING": STATUS_AMBER,
    "JOINING": STATUS_AMBER,
    "LAUNCHING": ACCENT_PURPLE,
    "QUEUED": STATUS_AMBER,
    "COOLDOWN": STATUS_AMBER,
    "TRAY_ONLY": STATUS_AMBER,
    "PARTIAL": STATUS_AMBER,
    "DISCONNECTED": STATUS_RED,
    "HOME_APP": STATUS_RED,
    "NOT_RUNNING": STATUS_RED,
    "NEED_ADMIN": STATUS_RED,
    "AUTH_ERROR": STATUS_RED,
    "OFFLINE": STATUS_AMBER,
    "STOPPED": STATUS_GRAY,
    "DISABLED": STATUS_GRAY,
    "UNKNOWN": STATUS_AMBER,
}

LOCK_COLORS = {
    "ACTIVE": STATUS_GREEN,
    "SHARED": STATUS_AMBER,
    "BLOCKED": STATUS_RED,
    "DISABLED": STATUS_GRAY,
}


def _status_tag(status: str) -> str:
    if status in ("IN_GAME", "ACTIVE"):
        return "ok"
    if status in ("DISCONNECTED", "HOME_APP", "NOT_RUNNING", "NEED_ADMIN", "AUTH_ERROR"):
        return "err"
    if status in ("STOPPED", "DISABLED"):
        return "muted"
    return "warn"


def build_app(
    *,
    start_mainloop: bool = True,
    autostart: bool = False,
    config_path: Path = CONFIG_PATH,
    accounts_path: Path = ACCOUNTS_PATH,
) -> tk.Tk:
    """Create and optionally run the Tkinter Multi-Account Auto-Rejoin Watchdog window."""
    cfg = load_config(config_path)
    store = AccountStore(accounts_path)
    accounts: list[AccountProfile] = store.load()
    auth_client = RobloxAuthClient()
    multi_guard = MultiInstanceGuard()
    if cfg.get("enable_multi_instance", True):
        multi_guard.acquire()

    root = tk.Tk()
    root.title("Roblox Auto-Rejoin Watchdog — Multi-Account")
    root.geometry("880x740")
    root.minsize(780, 640)
    root.configure(bg=BG_MAIN)

    ui_queue: queue.Queue[tuple[str, object]] = queue.Queue()

    def enqueue_log(msg: str) -> None:
        stamp = datetime.now().strftime("%H:%M:%S")
        ui_queue.put(("log", f"[{stamp}] {msg}"))

    def enqueue_single_status(snap: WatchdogSnapshot) -> None:
        ui_queue.put(("single_status", snap))

    def enqueue_multi_status(snap: MultiWatchdogSnapshot) -> None:
        ui_queue.put(("multi_status", snap))

    def enqueue_callback(fn) -> None:
        ui_queue.put(("callback", fn))

    single_ctrl = WatchdogController(cfg, on_log=enqueue_log, on_status=enqueue_single_status)
    multi_ctrl = MultiWatchdogController(
        cfg,
        accounts,
        auth_client=auth_client,
        cookie_getter=store.decrypt_cookie,
        multi_guard=multi_guard,
        on_log=enqueue_log,
        on_status=enqueue_multi_status,
    )

    def is_multi_mode() -> bool:
        return len(accounts) > 0

    def active_controller():
        return multi_ctrl if is_multi_mode() else single_ctrl

    # Tkinter form variables
    var_place_id = tk.StringVar(value=str(cfg["place_id"]))
    var_ps_url = tk.StringVar(value=str(cfg["private_server_url"]))
    var_disc_grace = tk.StringVar(value=str(cfg["disconnect_grace_sec"]))
    var_tp_grace = tk.StringVar(value=str(cfg["teleport_grace_sec"]))
    var_cooldown = tk.StringVar(value=str(cfg["relaunch_cooldown_sec"]))
    var_stagger = tk.StringVar(value=str(cfg.get("launch_stagger_sec", 8)))
    var_require_net = tk.BooleanVar(value=bool(cfg["require_internet"]))
    var_autostart = tk.BooleanVar(value=bool(cfg["auto_start_watchdog"]))
    var_multi_unlock = tk.BooleanVar(value=bool(cfg.get("enable_multi_instance", True)))
    var_auto_tile = tk.BooleanVar(value=bool(cfg.get("auto_tile_windows", False)))

    # Header/telemetry variables
    var_status_badge = tk.StringVar(value="STOPPED")
    var_lock_badge = tk.StringVar(value=f"MULTI-LOCK: {multi_guard.status}")
    var_mode_hint = tk.StringVar(value="")

    container = tk.Frame(root, bg=BG_MAIN, padx=14, pady=12)
    container.pack(fill="both", expand=True)

    # ------------------------------------------------------------------ Header
    header = tk.Frame(container, bg=BG_MAIN)
    header.pack(fill="x", pady=(0, 8))

    title_col = tk.Frame(header, bg=BG_MAIN)
    title_col.pack(side="left", fill="x", expand=True)

    tk.Label(
        title_col,
        text="Roblox Auto-Rejoin Watchdog",
        font=("Segoe UI", 14, "bold"),
        fg=TEXT_PRIMARY,
        bg=BG_MAIN,
        anchor="w",
    ).pack(anchor="w")

    target_badge_lbl = tk.Label(
        title_col,
        text="",
        font=("Segoe UI", 9),
        fg=TEXT_MUTED,
        bg=BG_MAIN,
        anchor="w",
    )
    target_badge_lbl.pack(anchor="w")

    def refresh_subtitle(place_id_val: str) -> None:
        mode_txt = f"Multi-Account ({len(accounts)} IDs)" if is_multi_mode() else "Single-Account Fallback"
        target_badge_lbl.config(text=f"Target: Anime Adventures (PlaceId {place_id_val}) • {mode_txt}")

    refresh_subtitle(str(cfg["place_id"]))

    right_pills = tk.Frame(header, bg=BG_MAIN)
    right_pills.pack(side="right", anchor="n")

    lock_pill = tk.Label(
        right_pills,
        textvariable=var_lock_badge,
        font=("Segoe UI", 8, "bold"),
        fg="#FFFFFF",
        bg=LOCK_COLORS.get(multi_guard.status, STATUS_GRAY),
        padx=8,
        pady=5,
    )
    lock_pill.pack(side="left", padx=(0, 6))

    admin_now = is_admin()
    priv_pill = tk.Label(
        right_pills,
        text="ADMIN" if admin_now else "STANDARD",
        font=("Segoe UI", 8, "bold"),
        fg="#FFFFFF",
        bg=STATUS_GREEN if admin_now else STATUS_AMBER,
        padx=8,
        pady=5,
    )
    priv_pill.pack(side="left", padx=(0, 6))

    pill_lbl = tk.Label(
        right_pills,
        textvariable=var_status_badge,
        font=("Segoe UI", 9, "bold"),
        fg="#FFFFFF",
        bg=STATUS_GRAY,
        padx=12,
        pady=5,
    )
    pill_lbl.pack(side="left")

    def make_card(parent: tk.Widget, heading: str, *, expand: bool = False) -> tk.Frame:
        outer = tk.Frame(parent, bg=BG_CARD, highlightbackground=BORDER_CARD, highlightthickness=1, padx=12, pady=10)
        outer.pack(fill="both" if expand else "x", expand=expand, pady=(0, 8))
        tk.Label(
            outer,
            text=heading,
            font=("Segoe UI", 10, "bold"),
            fg="#C4B5FD",
            bg=BG_CARD,
            anchor="w",
        ).pack(fill="x", pady=(0, 6))
        return outer

    # ---------------------------------------------- Accounts & Live Instances
    card_acc = make_card(container, "Accounts & Live Instances")

    style = ttk.Style(root)
    try:
        style.theme_use("clam")
    except tk.TclError:
        pass
    style.configure(
        "Dark.Treeview",
        background="#0B0D14",
        foreground=TEXT_PRIMARY,
        fieldbackground="#0B0D14",
        bordercolor=BORDER_CARD,
        borderwidth=0,
        rowheight=24,
        font=("Segoe UI", 9),
    )
    style.configure(
        "Dark.Treeview.Heading",
        background=BG_INPUT,
        foreground="#C4B5FD",
        bordercolor=BORDER_CARD,
        relief="flat",
        font=("Segoe UI", 9, "bold"),
    )
    style.map("Dark.Treeview", background=[("selected", ACCENT_PURPLE)], foreground=[("selected", "#FFFFFF")])
    style.map("Dark.Treeview.Heading", background=[("active", BORDER_CARD)])

    tree_wrap = tk.Frame(card_acc, bg="#0B0D14")
    tree_wrap.pack(fill="x")

    cols = ("on", "account", "status", "pid", "place", "rejoins", "event")
    tree = ttk.Treeview(tree_wrap, columns=cols, show="headings", height=6, style="Dark.Treeview", selectmode="browse")
    tree.heading("on", text="On")
    tree.heading("account", text="Account")
    tree.heading("status", text="Status")
    tree.heading("pid", text="PID")
    tree.heading("place", text="Place")
    tree.heading("rejoins", text="Rejoins")
    tree.heading("event", text="Last Event")

    tree.column("on", width=40, anchor="center", stretch=False)
    tree.column("account", width=160, anchor="w", stretch=False)
    tree.column("status", width=110, anchor="center", stretch=False)
    tree.column("pid", width=70, anchor="center", stretch=False)
    tree.column("place", width=95, anchor="center", stretch=False)
    tree.column("rejoins", width=58, anchor="center", stretch=False)
    tree.column("event", width=260, anchor="w", stretch=True)

    tree_sb = ttk.Scrollbar(tree_wrap, orient="vertical", command=tree.yview)
    tree.configure(yscrollcommand=tree_sb.set)
    tree.pack(side="left", fill="x", expand=True)
    tree_sb.pack(side="right", fill="y")

    tree.tag_configure("ok", foreground="#4ADE80")
    tree.tag_configure("warn", foreground="#FBBF24")
    tree.tag_configure("err", foreground="#F87171")
    tree.tag_configure("muted", foreground=TEXT_MUTED)

    acc_btn_bar = tk.Frame(card_acc, bg=BG_CARD)
    acc_btn_bar.pack(fill="x", pady=(8, 0))

    def make_small_btn(parent: tk.Widget, text: str, cmd, bg: str = BG_INPUT, fg: str = "#FFFFFF") -> tk.Button:
        btn = tk.Button(
            parent,
            text=text,
            command=cmd,
            font=("Segoe UI", 8, "bold"),
            fg=fg,
            bg=bg,
            activebackground=BORDER_CARD,
            activeforeground="#FFFFFF",
            relief="flat",
            padx=9,
            pady=5,
            cursor="hand2",
        )
        btn.pack(side="left", padx=(0, 5))
        return btn

    def selected_account_id() -> str | None:
        sel = tree.selection()
        if not sel:
            return None
        iid = sel[0]
        if iid == "__single__":
            return None
        return iid

    def refresh_lock_pill() -> None:
        var_lock_badge.set(f"MULTI-LOCK: {multi_guard.status}")
        lock_pill.config(bg=LOCK_COLORS.get(multi_guard.status, STATUS_GRAY))

    def populate_tree_from_multi(snap: MultiWatchdogSnapshot) -> None:
        prev_sel = tree.selection()
        tree.delete(*tree.get_children())
        for acc in snap.accounts:
            pid_str = str(acc.pid) if acc.pid is not None else "-"
            if acc.pid is not None and not acc.window_visible:
                pid_str = f"{acc.pid} (Tray)"
            tree.insert(
                "",
                "end",
                iid=acc.account_id,
                values=(
                    "ON" if acc.enabled else "OFF",
                    acc.label,
                    acc.status,
                    pid_str,
                    acc.place_id or "-",
                    str(acc.rejoin_count),
                    acc.last_event,
                ),
                tags=(_status_tag(acc.status),),
            )
        if prev_sel and tree.exists(prev_sel[0]):
            tree.selection_set(prev_sel[0])
        var_status_badge.set(snap.overall_status)
        pill_lbl.config(bg=STATUS_COLORS.get(snap.overall_status, STATUS_GRAY))
        priv_pill.config(text="ADMIN" if snap.is_admin else "STANDARD", bg=STATUS_GREEN if snap.is_admin else STATUS_AMBER)
        refresh_lock_pill()
        var_mode_hint.set(
            f"Active PIDs: {', '.join(str(p) for p in snap.all_pids) if snap.all_pids else 'None'} • {snap.multi_lock_detail}"
        )

    def populate_tree_from_single(snap: WatchdogSnapshot) -> None:
        tree.delete(*tree.get_children())
        if not snap.pids:
            pid_text = "-"
        elif not snap.visible_pids:
            pid_text = ", ".join(str(p) for p in snap.pids) + " (Tray)"
        else:
            pid_text = ", ".join(str(p) for p in snap.pids)
        tree.insert(
            "",
            "end",
            iid="__single__",
            values=(
                "ON",
                "Default (Single Mode)",
                snap.status,
                pid_text,
                snap.place_id or "-",
                str(snap.rejoin_count),
                snap.last_event,
            ),
            tags=(_status_tag(snap.status),),
        )
        var_status_badge.set(snap.status)
        pill_lbl.config(bg=STATUS_COLORS.get(snap.status, STATUS_GRAY))
        priv_pill.config(text="ADMIN" if snap.is_admin else "STANDARD", bg=STATUS_GREEN if snap.is_admin else STATUS_AMBER)
        refresh_lock_pill()
        var_mode_hint.set("Single-Account mode: click '+ Quick Login' (or '+ Add Cookie') to add Roblox accounts.")

    def sync_accounts_change(*, was_multi: bool) -> None:
        now_multi = is_multi_mode()
        if was_multi != now_multi:
            if single_ctrl.running:
                single_ctrl.stop()
            if multi_ctrl.running:
                multi_ctrl.stop()
            btn_toggle.config(text="Start Watchdog", bg=ACCENT_PURPLE)
            enqueue_log(
                "Switched to Multi-Account mode." if now_multi else "No accounts left — switched to Single-Account mode."
            )
        multi_ctrl.set_accounts(accounts)
        store.save(accounts)
        refresh_subtitle(var_place_id.get().strip() or DEFAULT_PLACE_ID)
        btn_rejoin_all.config(text="Rejoin All" if now_multi else "Rejoin Now")
        if now_multi:
            populate_tree_from_multi(multi_ctrl.inspect_snapshot())
        else:
            populate_tree_from_single(single_ctrl.inspect_snapshot())

    def open_account_dialog(existing: AccountProfile | None = None) -> None:
        dlg = tk.Toplevel(root)
        dlg.title("Edit Roblox Account" if existing else "Add Roblox Account")
        dlg.geometry("500x390")
        dlg.resizable(False, False)
        dlg.configure(bg=BG_MAIN)
        dlg.transient(root)
        dlg.grab_set()

        wrap = tk.Frame(dlg, bg=BG_CARD, highlightbackground=BORDER_CARD, highlightthickness=1, padx=14, pady=12)
        wrap.pack(fill="both", expand=True, padx=12, pady=12)

        v_alias = tk.StringVar(value=existing.alias if existing else "")
        v_cookie = tk.StringVar(value="")
        v_show_cookie = tk.BooleanVar(value=False)
        v_acc_place = tk.StringVar(value=existing.place_id if existing else "")
        v_acc_ps = tk.StringVar(value=existing.private_server_url if existing else "")
        v_enabled = tk.BooleanVar(value=existing.enabled if existing else True)
        v_verify_msg = tk.StringVar(
            value=(
                f"Stored user: {existing.display_name or existing.username} (@{existing.username}, ID {existing.user_id})"
                if existing and existing.username
                else "Not verified yet"
            )
        )
        verified_user: dict[str, str] = {
            "id": existing.user_id if existing else "",
            "name": existing.username if existing else "",
            "displayName": existing.display_name if existing else "",
        }
        verified_cookie_val = {"raw": ""}

        def add_dlg_entry(label: str, var: tk.StringVar, *, is_secret: bool = False) -> tk.Entry:
            r = tk.Frame(wrap, bg=BG_CARD)
            r.pack(fill="x", pady=4)
            tk.Label(r, text=label, width=22, font=("Segoe UI", 9), fg=TEXT_MUTED, bg=BG_CARD, anchor="w").pack(
                side="left"
            )
            e = tk.Entry(
                r,
                textvariable=var,
                font=("Segoe UI", 9),
                bg=BG_INPUT,
                fg=TEXT_PRIMARY,
                insertbackground=TEXT_PRIMARY,
                relief="flat",
                highlightbackground=BORDER_CARD,
                highlightthickness=1,
                show="*" if is_secret else "",
            )
            e.pack(side="left", fill="x", expand=True, ipady=4)
            return e

        add_dlg_entry("Alias (optional):", v_alias)
        cookie_ent = add_dlg_entry(
            ".ROBLOSECURITY Cookie:" if not existing else "New Cookie (optional):",
            v_cookie,
            is_secret=True,
        )

        cookie_opts = tk.Frame(wrap, bg=BG_CARD)
        cookie_opts.pack(fill="x", pady=(0, 4))

        def toggle_show_cookie() -> None:
            cookie_ent.config(show="" if v_show_cookie.get() else "*")

        tk.Checkbutton(
            cookie_opts,
            text="Show cookie",
            variable=v_show_cookie,
            command=toggle_show_cookie,
            font=("Segoe UI", 8),
            fg=TEXT_MUTED,
            bg=BG_CARD,
            selectcolor=BG_INPUT,
            activebackground=BG_CARD,
            activeforeground=TEXT_PRIMARY,
        ).pack(side="left")

        verify_lbl = tk.Label(
            wrap,
            textvariable=v_verify_msg,
            font=("Segoe UI", 8, "bold"),
            fg=STATUS_GREEN if (existing and existing.username) else TEXT_MUTED,
            bg=BG_CARD,
            anchor="w",
        )
        verify_lbl.pack(fill="x", pady=(2, 6))

        add_dlg_entry("Place ID Override:", v_acc_place)
        add_dlg_entry("Private Server Override:", v_acc_ps)

        tk.Checkbutton(
            wrap,
            text="Enabled in Multi-Account Watchdog",
            variable=v_enabled,
            font=("Segoe UI", 9),
            fg=TEXT_PRIMARY,
            bg=BG_CARD,
            selectcolor=BG_INPUT,
            activebackground=BG_CARD,
            activeforeground=TEXT_PRIMARY,
        ).pack(anchor="w", pady=(4, 6))

        tk.Label(
            wrap,
            text=(
                "Tip: Copy .ROBLOSECURITY from browser DevTools (F12 -> Application -> Cookies -> roblox.com).\n"
                "Cookies are encrypted locally using Windows DPAPI (never stored in plaintext)."
            ),
            font=("Segoe UI", 8),
            fg=TEXT_MUTED,
            bg=BG_CARD,
            justify="left",
            anchor="w",
        ).pack(fill="x", pady=(2, 8))

        dlg_btns = tk.Frame(wrap, bg=BG_CARD)
        dlg_btns.pack(fill="x", pady=(4, 0))

        def run_verify(*, save_after: bool = False) -> None:
            clean = normalize_cookie(v_cookie.get())
            if not clean:
                if existing and save_after:
                    finish_save(clean_cookie="")
                    return
                messagebox.showerror("Missing Cookie", "Please paste a valid .ROBLOSECURITY cookie.", parent=dlg)
                return

            btn_verify.config(state="disabled", text="Verifying...")
            btn_dlg_save.config(state="disabled")
            v_verify_msg.set("Contacting Roblox users API...")
            verify_lbl.config(fg=STATUS_AMBER)

            def _worker() -> None:
                try:
                    info = auth_client.fetch_authenticated_user(clean)
                except (RobloxAuthError, RobloxTransientError) as exc:
                    err_msg = str(exc)

                    def _fail() -> None:
                        if not dlg.winfo_exists():
                            return
                        btn_verify.config(state="normal", text="Verify Cookie")
                        btn_dlg_save.config(state="normal", text="Save Account")
                        v_verify_msg.set(f"Verification failed: {err_msg}")
                        verify_lbl.config(fg=STATUS_RED)

                    enqueue_callback(_fail)
                    return

                def _ok() -> None:
                    if not dlg.winfo_exists():
                        return
                    verified_user.update(info)
                    verified_cookie_val["raw"] = clean
                    btn_verify.config(state="normal", text="Verify Cookie")
                    btn_dlg_save.config(state="normal", text="Save Account")
                    v_verify_msg.set(
                        f"Verified: {info['displayName']} (@{info['name']}, ID {info['id']})"
                    )
                    verify_lbl.config(fg=STATUS_GREEN)
                    if save_after:
                        finish_save(clean_cookie=clean)

                enqueue_callback(_ok)

            threading.Thread(target=_worker, daemon=True).start()

        def finish_save(*, clean_cookie: str) -> None:
            place_ov = v_acc_place.get().strip()
            ps_ov = v_acc_ps.get().strip()
            if place_ov and not place_ov.isdigit():
                messagebox.showerror("Invalid Place ID", "Place ID override must contain digits only.", parent=dlg)
                return
            if ps_ov:
                try:
                    build_launch_uri(place_ov or var_place_id.get().strip() or DEFAULT_PLACE_ID, ps_ov)
                except ValueError as exc:
                    messagebox.showerror("Invalid Private Server", str(exc), parent=dlg)
                    return

            was_multi = is_multi_mode()
            if existing:
                if clean_cookie:
                    existing.encrypted_cookie = store.encrypt_cookie(clean_cookie)
                    existing.username = verified_user["name"]
                    existing.display_name = verified_user["displayName"]
                    existing.user_id = verified_user["id"]
                existing.alias = v_alias.get().strip()
                existing.place_id = place_ov
                existing.private_server_url = ps_ov
                existing.enabled = bool(v_enabled.get())
                enqueue_log(f"Updated account {existing.label}.")
            else:
                enc = store.encrypt_cookie(clean_cookie)
                new_acc = AccountProfile(
                    account_id=AccountProfile.new_id(),
                    alias=v_alias.get().strip(),
                    username=verified_user["name"],
                    display_name=verified_user["displayName"],
                    user_id=verified_user["id"],
                    enabled=bool(v_enabled.get()),
                    place_id=place_ov,
                    private_server_url=ps_ov,
                    encrypted_cookie=enc,
                )
                accounts.append(new_acc)
                enqueue_log(f"Added account {new_acc.label} (ID {new_acc.user_id}).")

            sync_accounts_change(was_multi=was_multi)
            dlg.destroy()

        def on_dlg_save() -> None:
            clean = normalize_cookie(v_cookie.get())
            if not clean:
                if existing:
                    finish_save(clean_cookie="")
                    return
                messagebox.showerror("Missing Cookie", "Please paste a .ROBLOSECURITY cookie.", parent=dlg)
                return
            if verified_cookie_val["raw"] == clean and verified_user.get("id"):
                finish_save(clean_cookie=clean)
            else:
                run_verify(save_after=True)

        def on_switch_to_quick_login() -> None:
            dlg.destroy()
            open_quick_login_dialog(existing)

        btn_verify = make_small_btn(dlg_btns, "Verify Cookie", lambda: run_verify(save_after=False))
        btn_dlg_save = make_small_btn(dlg_btns, "Save Account", on_dlg_save, bg=ACCENT_PURPLE)
        make_small_btn(dlg_btns, "Use Quick Login", on_switch_to_quick_login, bg="#0F766E")
        make_small_btn(dlg_btns, "Cancel", dlg.destroy)

    def open_quick_login_dialog(existing: AccountProfile | None = None) -> None:
        dlg = tk.Toplevel(root)
        dlg.title("Roblox Quick Login — Refresh Account" if existing else "Roblox Quick Login — Add Account")
        dlg.geometry("510x420")
        dlg.resizable(False, False)
        dlg.configure(bg=BG_MAIN)
        dlg.transient(root)
        dlg.grab_set()

        wrap = tk.Frame(dlg, bg=BG_CARD, highlightbackground=BORDER_CARD, highlightthickness=1, padx=14, pady=12)
        wrap.pack(fill="both", expand=True, padx=12, pady=12)

        v_alias = tk.StringVar(value=existing.alias if existing else "")
        v_acc_place = tk.StringVar(value=existing.place_id if existing else "")
        v_acc_ps = tk.StringVar(value=existing.private_server_url if existing else "")
        v_code_disp = tk.StringVar(value="------")
        v_ql_status = tk.StringVar(value="Generating Quick Login code...")

        def add_ql_entry(label: str, var: tk.StringVar) -> tk.Entry:
            r = tk.Frame(wrap, bg=BG_CARD)
            r.pack(fill="x", pady=3)
            tk.Label(r, text=label, width=22, font=("Segoe UI", 9), fg=TEXT_MUTED, bg=BG_CARD, anchor="w").pack(
                side="left"
            )
            e = tk.Entry(
                r,
                textvariable=var,
                font=("Segoe UI", 9),
                bg=BG_INPUT,
                fg=TEXT_PRIMARY,
                insertbackground=TEXT_PRIMARY,
                relief="flat",
                highlightbackground=BORDER_CARD,
                highlightthickness=1,
            )
            e.pack(side="left", fill="x", expand=True, ipady=4)
            return e

        add_ql_entry("Alias (optional):", v_alias)
        add_ql_entry("Place ID Override:", v_acc_place)
        add_ql_entry("Private Server Override:", v_acc_ps)

        code_card = tk.Frame(wrap, bg="#0B0D14", highlightbackground=BORDER_CARD, highlightthickness=1, padx=12, pady=10)
        code_card.pack(fill="x", pady=(10, 8))

        tk.Label(
            code_card,
            text="One-Time Quick Login Code",
            font=("Segoe UI", 8, "bold"),
            fg="#C4B5FD",
            bg="#0B0D14",
        ).pack()

        tk.Label(
            code_card,
            textvariable=v_code_disp,
            font=("Consolas", 24, "bold"),
            fg=TEXT_PRIMARY,
            bg="#0B0D14",
        ).pack(pady=(2, 4))

        ql_status_lbl = tk.Label(
            code_card,
            textvariable=v_ql_status,
            font=("Segoe UI", 9),
            fg=STATUS_AMBER,
            bg="#0B0D14",
            wraplength=430,
        )
        ql_status_lbl.pack()

        tk.Label(
            wrap,
            text=(
                "How to use:\n"
                "1. Click 'Open Roblox Quick Login' (or on phone: Roblox App -> Settings -> Quick Login).\n"
                "2. Enter the 6-character code above and click Confirm / Enter.\n"
                "3. This app will detect confirmation automatically and save the encrypted session."
            ),
            font=("Segoe UI", 8),
            fg=TEXT_MUTED,
            bg=BG_CARD,
            justify="left",
            anchor="w",
        ).pack(fill="x", pady=(2, 10))

        ql_btns = tk.Frame(wrap, bg=BG_CARD)
        ql_btns.pack(fill="x")

        session_ref: dict[str, QuickLoginSession | None] = {"cur": None}
        stop_evt_ref: dict[str, threading.Event] = {"evt": threading.Event()}
        saved_flag = {"done": False}

        def format_code(code: str) -> str:
            if len(code) == 6:
                return f"{code[:3]} {code[3:]}"
            return code

        def cancel_active_session_async() -> None:
            sess = session_ref["cur"]
            session_ref["cur"] = None
            if sess is not None and not saved_flag["done"]:
                threading.Thread(
                    target=lambda: auth_client.cancel_quick_login(sess.code, sess.private_key),
                    daemon=True,
                ).start()

        def on_validated(raw_cookie: str, user_info: dict[str, str]) -> None:
            if not dlg.winfo_exists():
                return
            place_ov = v_acc_place.get().strip()
            ps_ov = v_acc_ps.get().strip()
            if place_ov and not place_ov.isdigit():
                place_ov = existing.place_id if existing else ""
                enqueue_log("Quick Login: ignored non-numeric Place ID override.")
            if ps_ov:
                try:
                    build_launch_uri(place_ov or var_place_id.get().strip() or DEFAULT_PLACE_ID, ps_ov)
                except ValueError:
                    ps_ov = existing.private_server_url if existing else ""
                    enqueue_log("Quick Login: ignored invalid Private Server override.")

            was_multi = is_multi_mode()
            enc = store.encrypt_cookie(raw_cookie)
            target = existing or next((a for a in accounts if a.user_id == user_info["id"]), None)
            if target is not None:
                target.encrypted_cookie = enc
                target.username = user_info["name"]
                target.display_name = user_info["displayName"]
                target.user_id = user_info["id"]
                if v_alias.get().strip():
                    target.alias = v_alias.get().strip()
                if existing is not None or place_ov:
                    target.place_id = place_ov
                if existing is not None or ps_ov:
                    target.private_server_url = ps_ov
                target.enabled = True
                enqueue_log(f"Quick Login updated {target.label} (ID {target.user_id}).")
            else:
                new_acc = AccountProfile(
                    account_id=AccountProfile.new_id(),
                    alias=v_alias.get().strip(),
                    username=user_info["name"],
                    display_name=user_info["displayName"],
                    user_id=user_info["id"],
                    enabled=True,
                    place_id=place_ov,
                    private_server_url=ps_ov,
                    encrypted_cookie=enc,
                )
                accounts.append(new_acc)
                enqueue_log(f"Quick Login added {new_acc.label} (ID {new_acc.user_id}).")

            sync_accounts_change(was_multi=was_multi)
            dlg.destroy()

        def run_session(evt: threading.Event) -> None:
            try:
                sess = auth_client.create_quick_login()
            except (RobloxAuthError, RobloxTransientError) as exc:
                err_msg = str(exc)

                def _err_create() -> None:
                    if not dlg.winfo_exists() or evt.is_set():
                        return
                    v_code_disp.set("ERROR")
                    v_ql_status.set(f"Failed to create code: {err_msg}")
                    ql_status_lbl.config(fg=STATUS_RED)

                enqueue_callback(_err_create)
                return

            if evt.is_set():
                auth_client.cancel_quick_login(sess.code, sess.private_key)
                return

            session_ref["cur"] = sess

            def _show_code() -> None:
                if not dlg.winfo_exists() or evt.is_set():
                    return
                v_code_disp.set(format_code(sess.code))
                v_ql_status.set("Waiting for confirmation in Roblox...")
                ql_status_lbl.config(fg=STATUS_AMBER)

            enqueue_callback(_show_code)

            while not evt.is_set():
                if evt.wait(2.0):
                    break
                try:
                    st_data = auth_client.poll_quick_login_status(sess.code, sess.private_key)
                except (RobloxAuthError, RobloxTransientError) as exc:
                    err_poll = str(exc)

                    def _err_poll() -> None:
                        if not dlg.winfo_exists() or evt.is_set():
                            return
                        v_ql_status.set(f"Status check error: {err_poll} — click 'New Code'.")
                        ql_status_lbl.config(fg=STATUS_RED)

                    enqueue_callback(_err_poll)
                    return

                st = st_data.get("status", "")
                if st == "UserLinked":
                    acc_name = st_data.get("accountName") or "account"

                    def _linked() -> None:
                        if not dlg.winfo_exists() or evt.is_set():
                            return
                        v_ql_status.set(f"Detected @{acc_name} — click Confirm in Roblox...")
                        ql_status_lbl.config(fg="#60A5FA")

                    enqueue_callback(_linked)
                elif st == "Validated":
                    def _validating() -> None:
                        if not dlg.winfo_exists() or evt.is_set():
                            return
                        v_ql_status.set("Confirmed! Saving encrypted session...")
                        ql_status_lbl.config(fg=STATUS_GREEN)

                    enqueue_callback(_validating)
                    try:
                        raw_cookie, user_info = auth_client.exchange_quick_login(sess.code, sess.private_key)
                    except (RobloxAuthError, RobloxTransientError) as exc:
                        err_ex = str(exc)

                        def _err_ex() -> None:
                            if not dlg.winfo_exists() or evt.is_set():
                                return
                            v_ql_status.set(f"Login exchange failed: {err_ex}")
                            ql_status_lbl.config(fg=STATUS_RED)

                        enqueue_callback(_err_ex)
                        return

                    saved_flag["done"] = True
                    enqueue_callback(lambda rc=raw_cookie, ui=user_info: on_validated(rc, ui))
                    return
                elif st in ("Cancelled", "CodeInvalid", "Expired"):
                    def _stopped_st() -> None:
                        if not dlg.winfo_exists() or evt.is_set():
                            return
                        v_ql_status.set(f"Code {st} — click 'New Code' to generate another.")
                        ql_status_lbl.config(fg=STATUS_RED)

                    enqueue_callback(_stopped_st)
                    return

        def start_new_session() -> None:
            stop_evt_ref["evt"].set()
            cancel_active_session_async()
            saved_flag["done"] = False
            evt = threading.Event()
            stop_evt_ref["evt"] = evt
            v_code_disp.set("------")
            v_ql_status.set("Generating Quick Login code...")
            ql_status_lbl.config(fg=STATUS_AMBER)
            threading.Thread(target=run_session, args=(evt,), daemon=True).start()

        def on_copy_code() -> None:
            sess = session_ref["cur"]
            if not sess:
                return
            root.clipboard_clear()
            root.clipboard_append(sess.code)
            root.update_idletasks()
            enqueue_log(f"Copied Quick Login code {sess.code} to clipboard.")

        def on_open_quick_login_web() -> None:
            webbrowser.open(QUICK_LOGIN_CONFIRM_URL)

        def on_close_ql() -> None:
            stop_evt_ref["evt"].set()
            cancel_active_session_async()
            if dlg.winfo_exists():
                dlg.destroy()

        dlg.protocol("WM_DELETE_WINDOW", on_close_ql)

        make_small_btn(ql_btns, "Copy Code", on_copy_code)
        make_small_btn(ql_btns, "Open Roblox Quick Login", on_open_quick_login_web, bg=ACCENT_PURPLE)
        make_small_btn(ql_btns, "New Code", start_new_session)
        make_small_btn(ql_btns, "Cancel", on_close_ql)

        start_new_session()

    def on_add_account() -> None:
        open_account_dialog(None)

    def on_quick_login() -> None:
        open_quick_login_dialog(None)

    def on_edit_account() -> None:
        acc_id = selected_account_id()
        if not acc_id:
            messagebox.showinfo("Select Account", "Select an account row first.", parent=root)
            return
        acc = next((a for a in accounts if a.account_id == acc_id), None)
        if acc:
            open_account_dialog(acc)

    def on_remove_account() -> None:
        acc_id = selected_account_id()
        if not acc_id:
            messagebox.showinfo("Select Account", "Select an account row to remove.", parent=root)
            return
        acc = next((a for a in accounts if a.account_id == acc_id), None)
        if not acc:
            return
        if not messagebox.askyesno("Remove Account", f"Remove {acc.label} from Watchdog?", parent=root):
            return
        was_multi = is_multi_mode()
        accounts[:] = [a for a in accounts if a.account_id != acc_id]
        enqueue_log(f"Removed account {acc.label}.")
        sync_accounts_change(was_multi=was_multi)

    def on_toggle_account_enabled() -> None:
        acc_id = selected_account_id()
        if not acc_id:
            messagebox.showinfo("Select Account", "Select an account row first.", parent=root)
            return
        acc = next((a for a in accounts if a.account_id == acc_id), None)
        if not acc:
            return
        acc.enabled = not acc.enabled
        sync_accounts_change(was_multi=True)
        enqueue_log(f"{acc.label} -> {'ENABLED' if acc.enabled else 'DISABLED'}.")

    def on_rejoin_selected() -> None:
        acc_id = selected_account_id()
        if not acc_id:
            if not is_multi_mode():
                on_rejoin_all()
            else:
                messagebox.showinfo("Select Account", "Select an account row to rejoin.", parent=root)
            return
        new_cfg = read_form_config(show_error=True)
        if not new_cfg:
            return
        multi_ctrl.update_config(new_cfg)
        threading.Thread(target=lambda: multi_ctrl.rejoin_account(acc_id, "Manual Rejoin"), daemon=True).start()

    def on_kill_selected() -> None:
        acc_id = selected_account_id()
        if not acc_id:
            messagebox.showinfo("Select Account", "Select an account row to close.", parent=root)
            return
        threading.Thread(target=lambda: multi_ctrl.kill_account(acc_id), daemon=True).start()

    def on_tile_windows() -> None:
        threading.Thread(target=multi_ctrl.tile_windows, daemon=True).start()

    def on_unlock_multi() -> None:
        if not messagebox.askyesno(
            "Unlock Multi-Instance",
            "Existing Roblox windows hold ROBLOX_singletonEvent.\n"
            "Close running Roblox processes now so Watchdog can unlock Multi-Instance?",
            parent=root,
        ):
            return

        def _worker() -> None:
            multi_ctrl.close_all_and_unlock_multi()
            enqueue_callback(refresh_lock_pill)

        threading.Thread(target=_worker, daemon=True).start()

    make_small_btn(acc_btn_bar, "+ Quick Login", on_quick_login, bg=ACCENT_PURPLE)
    make_small_btn(acc_btn_bar, "+ Add Cookie", on_add_account)
    make_small_btn(acc_btn_bar, "Edit", on_edit_account)
    make_small_btn(acc_btn_bar, "Remove", on_remove_account)
    make_small_btn(acc_btn_bar, "Toggle On/Off", on_toggle_account_enabled)
    make_small_btn(acc_btn_bar, "Rejoin Selected", on_rejoin_selected)
    make_small_btn(acc_btn_bar, "Kill Selected", on_kill_selected)
    make_small_btn(acc_btn_bar, "Tile Windows", on_tile_windows)
    make_small_btn(acc_btn_bar, "Unlock Multi", on_unlock_multi, bg="#B45309")

    tree.bind("<Double-1>", lambda _e: on_edit_account())

    tk.Label(
        card_acc,
        textvariable=var_mode_hint,
        font=("Segoe UI", 8),
        fg=TEXT_MUTED,
        bg=BG_CARD,
        anchor="w",
    ).pack(fill="x", pady=(6, 0))

    # ----------------------------------------------------------- Settings Card
    card_cfg = make_card(container, "Target & Timing Settings")

    def make_entry(parent: tk.Widget, label: str, var: tk.StringVar) -> tk.Entry:
        row = tk.Frame(parent, bg=BG_CARD)
        row.pack(fill="x", pady=3)
        tk.Label(row, text=label, width=22, font=("Segoe UI", 9), fg=TEXT_MUTED, bg=BG_CARD, anchor="w").pack(side="left")
        ent = tk.Entry(
            row,
            textvariable=var,
            font=("Segoe UI", 9),
            bg=BG_INPUT,
            fg=TEXT_PRIMARY,
            insertbackground=TEXT_PRIMARY,
            relief="flat",
            highlightbackground=BORDER_CARD,
            highlightthickness=1,
        )
        ent.pack(side="left", fill="x", expand=True, ipady=4)
        return ent

    make_entry(card_cfg, "Place ID:", var_place_id)
    make_entry(card_cfg, "Private Server URL/Code:", var_ps_url)

    num_row = tk.Frame(card_cfg, bg=BG_CARD)
    num_row.pack(fill="x", pady=(6, 4))

    def make_mini_num(label: str, var: tk.StringVar) -> None:
        box = tk.Frame(num_row, bg=BG_CARD)
        box.pack(side="left", fill="x", expand=True, padx=(0, 8))
        tk.Label(box, text=label, font=("Segoe UI", 8), fg=TEXT_MUTED, bg=BG_CARD, anchor="w").pack(anchor="w")
        tk.Entry(
            box,
            textvariable=var,
            font=("Segoe UI", 9),
            bg=BG_INPUT,
            fg=TEXT_PRIMARY,
            insertbackground=TEXT_PRIMARY,
            relief="flat",
            highlightbackground=BORDER_CARD,
            highlightthickness=1,
            width=8,
        ).pack(fill="x", ipady=3)

    make_mini_num("Disconnect Grace (s)", var_disc_grace)
    make_mini_num("Teleport Grace (s)", var_tp_grace)
    make_mini_num("Relaunch Cooldown (s)", var_cooldown)
    make_mini_num("Launch Stagger (s)", var_stagger)

    chk_row = tk.Frame(card_cfg, bg=BG_CARD)
    chk_row.pack(fill="x", pady=(4, 2))
    for text, var in (
        ("Require Internet Check", var_require_net),
        ("Auto-Start Watchdog on Open", var_autostart),
        ("Multi-Instance Unlock", var_multi_unlock),
        ("Auto-Tile Windows", var_auto_tile),
    ):
        tk.Checkbutton(
            chk_row,
            text=text,
            variable=var,
            font=("Segoe UI", 9),
            fg=TEXT_PRIMARY,
            bg=BG_CARD,
            selectcolor=BG_INPUT,
            activebackground=BG_CARD,
            activeforeground=TEXT_PRIMARY,
        ).pack(side="left", padx=(0, 12))

    # -------------------------------------------------------------- Action Bar
    action_bar = tk.Frame(container, bg=BG_MAIN)
    action_bar.pack(fill="x", pady=(0, 8))

    def parse_positive_int(raw: str, label: str, *, allow_zero: bool = False) -> int:
        try:
            val = int(float(raw.strip()))
            if val < (0 if allow_zero else 1):
                raise ValueError
            return val
        except ValueError:
            raise ValueError(f"{label} must be >= {0 if allow_zero else 1}")

    def read_form_config(*, show_error: bool = True) -> dict | None:
        pid = var_place_id.get().strip() or DEFAULT_PLACE_ID
        ps = var_ps_url.get().strip()
        try:
            build_launch_uri(pid, ps)
            disc = parse_positive_int(var_disc_grace.get(), "Disconnect Grace")
            tp = parse_positive_int(var_tp_grace.get(), "Teleport Grace")
            cd = parse_positive_int(var_cooldown.get(), "Relaunch Cooldown")
            stag = parse_positive_int(var_stagger.get(), "Launch Stagger", allow_zero=True)
        except ValueError as exc:
            if show_error:
                messagebox.showerror("Invalid Setting", str(exc), parent=root)
            return None

        return {
            **single_ctrl.config,
            "place_id": pid,
            "private_server_url": ps,
            "disconnect_grace_sec": disc,
            "teleport_grace_sec": tp,
            "relaunch_cooldown_sec": cd,
            "launch_stagger_sec": stag,
            "require_internet": bool(var_require_net.get()),
            "auto_start_watchdog": bool(var_autostart.get()),
            "enable_multi_instance": bool(var_multi_unlock.get()),
            "auto_tile_windows": bool(var_auto_tile.get()),
        }

    def apply_saved_config(saved: dict) -> None:
        single_ctrl.update_config(saved)
        multi_ctrl.update_config(saved)
        if saved.get("enable_multi_instance", True):
            multi_guard.acquire()
        else:
            multi_guard.release()
        refresh_lock_pill()
        refresh_subtitle(saved["place_id"])

    def on_save() -> None:
        new_cfg = read_form_config(show_error=True)
        if not new_cfg:
            return
        saved = save_config(config_path, new_cfg)
        apply_saved_config(saved)
        enqueue_log(f"Settings saved -> PlaceId={saved['place_id']}")

    def toggle_watchdog() -> None:
        ctrl = active_controller()
        if ctrl.running:
            ctrl.stop()
            btn_toggle.config(text="Start Watchdog", bg=ACCENT_PURPLE)
        else:
            new_cfg = read_form_config(show_error=True)
            if not new_cfg:
                return
            saved = save_config(config_path, new_cfg)
            apply_saved_config(saved)
            ctrl.start()
            btn_toggle.config(text="Stop Watchdog", bg=STATUS_RED)

    def on_rejoin_all() -> None:
        new_cfg = read_form_config(show_error=True)
        if not new_cfg:
            return
        apply_saved_config(new_cfg)
        if is_multi_mode():
            threading.Thread(target=lambda: multi_ctrl.rejoin_all("Manual Rejoin All", stagger=True), daemon=True).start()
        else:
            def _single_rejoin() -> None:
                snap = single_ctrl.rejoin_now("Manual Rejoin")
                enqueue_single_status(snap)

            threading.Thread(target=_single_rejoin, daemon=True).start()

    def on_copy_luau() -> None:
        if not LUAU_PATH.exists():
            messagebox.showerror("Missing File", f"Not found: {LUAU_PATH}", parent=root)
            return
        content = LUAU_PATH.read_text(encoding="utf-8")
        root.clipboard_clear()
        root.clipboard_append(content)
        root.update_idletasks()
        enqueue_log("Copied auto_reconnect.lua to clipboard.")

    def on_run_as_admin() -> None:
        if os.name != "nt":
            return
        py_exe = Path(sys.executable)
        pyw_exe = py_exe.with_name("pythonw.exe")
        target_exe = str(pyw_exe if pyw_exe.exists() else py_exe)
        params = f'"{Path(__file__).resolve()}" --autostart'
        ret = int(ctypes.windll.shell32.ShellExecuteW(None, "runas", target_exe, params, str(BASE_DIR), 1))
        if ret > 32:
            if single_ctrl.running:
                single_ctrl.stop()
            if multi_ctrl.running:
                multi_ctrl.stop()
            multi_guard.release()
            root.destroy()
        else:
            enqueue_log(f"UAC elevation cancelled or failed (code {ret}).")

    btn_toggle = tk.Button(
        action_bar,
        text="Start Watchdog",
        command=toggle_watchdog,
        font=("Segoe UI", 10, "bold"),
        fg="#FFFFFF",
        bg=ACCENT_PURPLE,
        activebackground=ACCENT_PURPLE_HOVER,
        activeforeground="#FFFFFF",
        relief="flat",
        padx=12,
        pady=8,
        cursor="hand2",
    )
    btn_toggle.pack(side="left", fill="x", expand=True, padx=(0, 5))

    btn_rejoin_all = tk.Button(
        action_bar,
        text="Rejoin All" if is_multi_mode() else "Rejoin Now",
        command=on_rejoin_all,
        font=("Segoe UI", 9, "bold"),
        fg="#FFFFFF",
        bg=BG_INPUT,
        activebackground=BORDER_CARD,
        activeforeground="#FFFFFF",
        relief="flat",
        padx=10,
        pady=8,
        cursor="hand2",
    )
    btn_rejoin_all.pack(side="left", padx=(0, 5))

    tk.Button(
        action_bar,
        text="Save",
        command=on_save,
        font=("Segoe UI", 9, "bold"),
        fg="#FFFFFF",
        bg=BG_INPUT,
        activebackground=BORDER_CARD,
        activeforeground="#FFFFFF",
        relief="flat",
        padx=10,
        pady=8,
        cursor="hand2",
    ).pack(side="left", padx=(0, 5))

    tk.Button(
        action_bar,
        text="Copy Luau",
        command=on_copy_luau,
        font=("Segoe UI", 9, "bold"),
        fg="#C4B5FD",
        bg=BG_INPUT,
        activebackground=BORDER_CARD,
        activeforeground="#FFFFFF",
        relief="flat",
        padx=10,
        pady=8,
        cursor="hand2",
    ).pack(side="left", padx=(0, 5) if not admin_now else (0, 0))

    if not admin_now:
        tk.Button(
            action_bar,
            text="Run as Admin",
            command=on_run_as_admin,
            font=("Segoe UI", 9, "bold"),
            fg="#FFFFFF",
            bg="#B45309",
            activebackground=STATUS_AMBER,
            activeforeground="#FFFFFF",
            relief="flat",
            padx=10,
            pady=8,
            cursor="hand2",
        ).pack(side="left")

    # ------------------------------------------------------- Activity Log Card
    card_log = tk.Frame(container, bg=BG_CARD, highlightbackground=BORDER_CARD, highlightthickness=1, padx=12, pady=10)
    card_log.pack(fill="both", expand=True)

    log_hdr = tk.Frame(card_log, bg=BG_CARD)
    log_hdr.pack(fill="x", pady=(0, 6))
    tk.Label(log_hdr, text="Activity Log", font=("Segoe UI", 10, "bold"), fg="#C4B5FD", bg=BG_CARD).pack(side="left")

    def clear_log() -> None:
        log_box.configure(state="normal")
        log_box.delete("1.0", "end")
        log_box.configure(state="disabled")

    tk.Button(
        log_hdr,
        text="Clear",
        command=clear_log,
        font=("Segoe UI", 8),
        fg=TEXT_MUTED,
        bg=BG_INPUT,
        relief="flat",
        padx=8,
        pady=2,
        cursor="hand2",
    ).pack(side="right")

    log_box = scrolledtext.ScrolledText(
        card_log,
        height=7,
        font=("Consolas", 9),
        bg="#0B0D14",
        fg=TEXT_PRIMARY,
        insertbackground=TEXT_PRIMARY,
        relief="flat",
        state="disabled",
        wrap="word",
    )
    log_box.pack(fill="both", expand=True)

    def append_log_line(line: str) -> None:
        log_box.configure(state="normal")
        log_box.insert("end", line + "\n")
        log_box.see("end")
        log_box.configure(state="disabled")

    after_id: str | None = None
    destroyed = False

    def poll_ui_queue() -> None:
        nonlocal after_id
        if destroyed:
            return
        try:
            while True:
                kind, payload = ui_queue.get_nowait()
                if kind == "log":
                    append_log_line(str(payload))
                elif kind == "single_status" and isinstance(payload, WatchdogSnapshot):
                    if not is_multi_mode():
                        populate_tree_from_single(payload)
                elif kind == "multi_status" and isinstance(payload, MultiWatchdogSnapshot):
                    if is_multi_mode():
                        populate_tree_from_multi(payload)
                elif kind == "callback" and callable(payload):
                    payload()
        except queue.Empty:
            pass
        after_id = root.after(250, poll_ui_queue)

    def on_destroy(event: tk.Event) -> None:
        nonlocal destroyed, after_id
        if event.widget is not root or destroyed:
            return
        destroyed = True
        if after_id is not None:
            try:
                root.after_cancel(after_id)
            except tk.TclError:
                pass
            after_id = None
        if single_ctrl.running:
            single_ctrl.stop()
        if multi_ctrl.running:
            multi_ctrl.stop()
        multi_guard.release()

    root.bind("<Destroy>", on_destroy)

    # Initial read-only snapshot
    if is_multi_mode():
        populate_tree_from_multi(multi_ctrl.inspect_snapshot())
        enqueue_log(f"Loaded {len(accounts)} Roblox account(s) • PlaceId {cfg['place_id']}.")
    else:
        populate_tree_from_single(single_ctrl.inspect_snapshot())
        enqueue_log(f"Loaded Anime Adventures target (PlaceId {cfg['place_id']}) [Single-Account mode].")

    if cfg.get("enable_multi_instance", True):
        enqueue_log(f"Multi-Lock ({multi_guard.status}): {multi_guard.detail}")

    if autostart or cfg.get("auto_start_watchdog"):
        active_controller().start()
        btn_toggle.config(text="Stop Watchdog", bg=STATUS_RED)

    after_id = root.after(250, poll_ui_queue)
    if start_mainloop:
        root.mainloop()
    return root


def find_app_browser_exe() -> Path | None:
    """Locate Microsoft Edge or Google Chrome for launching the native desktop app window."""
    local_app = os.environ.get("LOCALAPPDATA") or ""
    candidates = [
        Path(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
        Path(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
        Path(local_app) / "Microsoft" / "Edge" / "Application" / "msedge.exe",
        Path(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        Path(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
        Path(local_app) / "Google" / "Chrome" / "Application" / "chrome.exe",
    ]
    for cand in candidates:
        try:
            if cand.is_file():
                return cand
        except OSError:
            continue
    return None


def run_desktop_app(
    *,
    autostart: bool = False,
    port: int = 0,
    no_browser: bool = False,
    config_path: Path = CONFIG_PATH,
    accounts_path: Path = ACCOUNTS_PATH,
) -> int:
    """Launch the local loopback server and open the modern WebView/Edge desktop window."""
    srv = WatchdogWebServer(config_path=config_path, accounts_path=accounts_path, port=port)
    url = srv.start_http()
    if autostart or srv.config.get("auto_start_watchdog"):
        srv.start_watchdog()

    browser_proc: subprocess.Popen | None = None
    if not no_browser:
        browser_exe = find_app_browser_exe()
        if browser_exe is not None:
            local_app = os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
            profile_dir = Path(local_app) / "RobloxAutoRejoinAppProfile"
            profile_dir.mkdir(parents=True, exist_ok=True)
            browser_proc = subprocess.Popen(
                [
                    str(browser_exe),
                    f"--app={url}",
                    "--window-size=1220,780",
                    f"--user-data-dir={profile_dir}",
                    "--no-first-run",
                    "--no-default-browser-check",
                ],
                cwd=str(BASE_DIR),
            )
        else:
            webbrowser.open(url)
    else:
        print(f"Watchdog UI running at {url}", flush=True)

    stop_flag = False

    def handle_sig(*_args: object) -> None:
        nonlocal stop_flag
        stop_flag = True

    signal.signal(signal.SIGINT, handle_sig)
    started_at = time.monotonic()
    try:
        while not stop_flag:
            if srv.window_closed_event.wait(0.5):
                # Small grace for any concurrent beacon/admin relaunch
                time.sleep(0.25)
                break
            now = time.monotonic()
            if (
                not no_browser
                and browser_proc is not None
                and browser_proc.poll() is not None
                and (now - started_at) > 15.0
                and (now - srv.last_heartbeat_at) > 12.0
            ):
                break
    finally:
        srv.stop()
    return 0


def run_headless(config_path: Path = CONFIG_PATH, accounts_path: Path = ACCOUNTS_PATH) -> int:
    """Run watchdog in console mode until interrupted (Multi-Account if accounts exist, else Single)."""
    cfg = load_config(config_path)
    store = AccountStore(accounts_path)
    accounts = store.load()
    guard = MultiInstanceGuard()
    if cfg.get("enable_multi_instance", True):
        guard.acquire()

    def on_log(msg: str) -> None:
        stamp = datetime.now().strftime("%H:%M:%S")
        print(f"[{stamp}] {msg}", flush=True)

    if accounts:
        controller = MultiWatchdogController(
            cfg,
            accounts,
            cookie_getter=store.decrypt_cookie,
            multi_guard=guard,
            on_log=on_log,
        )
    else:
        controller = WatchdogController(cfg, on_log=on_log)

    stop_flag = False

    def handle_sig(*_args: object) -> None:
        nonlocal stop_flag
        stop_flag = True

    signal.signal(signal.SIGINT, handle_sig)
    controller.start()
    try:
        while not stop_flag:
            time.sleep(0.5)
    finally:
        controller.stop()
        guard.release()
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Roblox Auto-Rejoin Watchdog (Single & Multi-Account)")
    parser.add_argument("--autostart", action="store_true", help="Open GUI and start watchdog automatically")
    parser.add_argument("--headless", action="store_true", help="Run watchdog in console mode without GUI")
    parser.add_argument("--check-once", action="store_true", help="Print read-only live status JSON and exit")
    parser.add_argument("--tk", action="store_true", help="Use legacy Tkinter desktop window")
    parser.add_argument("--port", type=int, default=0, help="Bind local UI server to specific port")
    parser.add_argument("--no-browser", action="store_true", help="Start UI server without opening Edge window")
    args = parser.parse_args(argv)

    if args.check_once:
        cfg = load_config(CONFIG_PATH)
        store = AccountStore(ACCOUNTS_PATH)
        accounts = store.load()
        guard = MultiInstanceGuard()
        if cfg.get("enable_multi_instance", True):
            guard.acquire()
        try:
            if accounts:
                ctrl = MultiWatchdogController(cfg, accounts, cookie_getter=store.decrypt_cookie, multi_guard=guard)
                snap = ctrl.inspect_snapshot()
                print(json.dumps(dataclasses.asdict(snap), indent=2, ensure_ascii=False))
            else:
                ctrl_single = WatchdogController(cfg)
                snap_single = ctrl_single.inspect_snapshot()
                payload = dataclasses.asdict(snap_single)
                payload["multi_lock_status"] = guard.status
                payload["multi_lock_detail"] = guard.detail
                print(json.dumps(payload, indent=2, ensure_ascii=False))
        finally:
            guard.release()
        return 0

    if args.headless:
        return run_headless(CONFIG_PATH, ACCOUNTS_PATH)

    if args.tk:
        build_app(start_mainloop=True, autostart=args.autostart, config_path=CONFIG_PATH, accounts_path=ACCOUNTS_PATH)
        return 0

    return run_desktop_app(
        autostart=args.autostart,
        port=args.port,
        no_browser=args.no_browser,
        config_path=CONFIG_PATH,
        accounts_path=ACCOUNTS_PATH,
    )


if __name__ == "__main__":
    sys.exit(main())
