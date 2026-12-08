(() => {
  "use strict";

  const APP_TOKEN = (document.querySelector('meta[name="app-token"]')?.getAttribute("content") || "").trim();

  const RUNNING_STATUSES = new Set(["IN_GAME", "TELEPORTING", "JOINING", "LAUNCHING", "QUEUED"]);
  const ATTENTION_STATUSES = new Set([
    "DISCONNECTED",
    "HOME_APP",
    "NOT_RUNNING",
    "NEED_ADMIN",
    "AUTH_ERROR",
    "TRAY_ONLY",
    "OFFLINE",
    "COOLDOWN",
  ]);

  const STATUS_LABELS = {
    IN_GAME: "กำลังเล่น",
    TELEPORTING: "กำลังย้ายแมพ",
    JOINING: "กำลังเข้าเกม",
    LAUNCHING: "กำลังเปิดเกม",
    QUEUED: "รอคิวเปิด",
    COOLDOWN: "รอคูลดาวน์",
    TRAY_ONLY: "ค้างใน Tray",
    DISCONNECTED: "หลุดการเชื่อมต่อ",
    HOME_APP: "ค้างหน้า Home",
    NOT_RUNNING: "เกมปิด / แครช",
    NEED_ADMIN: "ต้องเปิดแบบ Admin",
    AUTH_ERROR: "Cookie หมดอายุ",
    OFFLINE: "ไม่มีอินเทอร์เน็ต",
    STOPPED: "ว่าง",
    DISABLED: "ปิด Auto-Rejoin",
    UNKNOWN: "กำลังตรวจสอบ",
    PARTIAL: "ทำงานบางส่วน",
    ACTIVE: "กำลังทำงาน",
  };

  const state = {
    server: null,
    search: "",
    filter: "all",
    sort: "recent",
    selectedIds: new Set(),
    lastCardsSig: "",
    lastLogsSig: "",
    draggingId: null,
    editingAccountId: null,
    accModalTab: "quick",
    qlSessionId: null,
    qlCode: "",
    qlConfirmUrl: "https://www.roblox.com/crossdevicelogin/ConfirmCode",
    qlTimer: null,
    settingsHydrated: false,
    confirmCallback: null,
  };

  // DOM shortcuts
  const $ = (id) => document.getElementById(id);

  function escapeHtml(val) {
    return String(val ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function statusTone(status) {
    if (status === "IN_GAME" || status === "ACTIVE") return "ok";
    if (
      status === "DISCONNECTED" ||
      status === "HOME_APP" ||
      status === "NOT_RUNNING" ||
      status === "NEED_ADMIN" ||
      status === "AUTH_ERROR"
    ) {
      return "err";
    }
    if (status === "STOPPED" || status === "DISABLED") return "muted";
    return "warn";
  }

  function formatRelativeTime(epochSec) {
    if (!epochSec || epochSec <= 0) return "ยังไม่เคยเปิด";
    const diff = Math.max(0, Math.floor(Date.now() / 1000 - epochSec));
    if (diff < 60) return "เมื่อสักครู่";
    if (diff < 3600) return `${Math.floor(diff / 60)} นาทีที่แล้ว`;
    if (diff < 86400) return `${Math.floor(diff / 3600)} ชม. ที่แล้ว`;
    return `${Math.floor(diff / 86400)} วันที่แล้ว`;
  }

  async function api(path, options = {}) {
    const method = (options.method || "GET").toUpperCase();
    const headers = { ...(options.headers || {}) };
    if (method !== "GET") {
      headers["X-App-Token"] = APP_TOKEN;
      if (options.body !== undefined && !headers["Content-Type"]) {
        headers["Content-Type"] = "application/json";
      }
    }
    const resp = await fetch(path, {
      method,
      headers,
      body: options.body !== undefined ? JSON.stringify(options.body) : undefined,
    });
    const text = await resp.text();
    let data = {};
    try {
      data = text ? JSON.parse(text) : {};
    } catch {
      data = { error: text || `HTTP ${resp.status}` };
    }
    if (!resp.ok) {
      throw new Error(data.error || `HTTP ${resp.status}`);
    }
    return data;
  }

  function showToast(message, tone = "info") {
    const stack = $("toast-stack");
    const el = document.createElement("div");
    el.className = `toast ${tone === "ok" ? "ok" : tone === "err" ? "err" : ""}`;
    el.textContent = message;
    stack.appendChild(el);
    setTimeout(() => {
      el.remove();
    }, 3400);
  }

  function categorizeAccount(acc) {
    if (RUNNING_STATUSES.has(acc.status) || acc.pid !== null) {
      if (ATTENTION_STATUSES.has(acc.status)) return "attention";
      return "running";
    }
    if (ATTENTION_STATUSES.has(acc.status)) return "attention";
    return "idle";
  }

  function getFilteredSortedAccounts(accounts) {
    const q = state.search.trim().toLowerCase();
    let list = accounts.filter((acc) => {
      if (q) {
        const hay = `${acc.label} ${acc.username} ${acc.display_name} ${acc.user_id} ${acc.place_id}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      if (state.filter === "all") return true;
      return categorizeAccount(acc) === state.filter;
    });

    list = [...list];
    if (state.sort === "name") {
      list.sort((a, b) => (a.label || "").localeCompare(b.label || "", "th"));
    } else if (state.sort === "status") {
      const rank = (acc) => {
        const cat = categorizeAccount(acc);
        if (cat === "attention") return 0;
        if (cat === "running") return 1;
        return 2;
      };
      list.sort((a, b) => rank(a) - rank(b) || (a.label || "").localeCompare(b.label || "", "th"));
    } else {
      list.sort((a, b) => (b.last_used_at || 0) - (a.last_used_at || 0));
    }
    return list;
  }

  function renderHeaderAndFooter(s) {
    const accounts = s.accounts || [];
    $("hdr-count").textContent = String(accounts.length);

    // Multi-instance pill
    const multiBtn = $("btn-multi-toggle");
    const multiDot = $("multi-lock-dot");
    const multiActive = s.multi_lock_status === "ACTIVE" || s.multi_lock_status === "SHARED";
    multiBtn.setAttribute("aria-pressed", multiActive ? "true" : "false");
    multiDot.className = "status-dot";
    if (s.multi_lock_status === "ACTIVE" || s.multi_lock_status === "SHARED") {
      multiDot.classList.add(s.multi_lock_status === "ACTIVE" ? "green" : "amber");
    } else if (s.multi_lock_status === "BLOCKED") {
      multiDot.classList.add("red");
    }

    // Auto-Rejoin Watchdog pill
    const rejoinBtn = $("btn-rejoin-toggle");
    const rejoinDot = $("rejoin-status-dot");
    rejoinBtn.setAttribute("aria-pressed", s.running ? "true" : "false");
    rejoinDot.className = `status-dot ${s.running ? "green" : ""}`;
    $("rejoin-pill-text").textContent = s.running ? "Auto-Rejoin: เปิด" : "Auto-Rejoin";

    // Filter counts
    const counts = { all: accounts.length, running: 0, idle: 0, attention: 0 };
    for (const acc of accounts) {
      counts[categorizeAccount(acc)] += 1;
    }
    $("cnt-all").textContent = String(counts.all);
    $("cnt-running").textContent = String(counts.running);
    $("cnt-idle").textContent = String(counts.idle);
    $("cnt-attention").textContent = String(counts.attention);

    // Bottom status bar
    const runningPids = (s.all_pids || []).length;
    const footerDot = $("footer-running-dot");
    footerDot.className = `status-dot ${runningPids > 0 ? "green" : ""}`;
    $("footer-running-text").textContent = `กำลังทำงาน ${runningPids}`;
    $("footer-rejoin-text").textContent = s.running ? "Auto-Rejoin: เฝ้าดูอยู่" : "Auto-Rejoin: ปิดอยู่";
    $("footer-version").textContent = s.roblox_version || "unknown";

    const privBadge = $("footer-priv-badge");
    privBadge.textContent = s.is_admin ? "ADMIN" : "STANDARD";
    privBadge.className = `priv-badge ${s.is_admin ? "admin" : ""}`;
    $("btn-run-admin").classList.toggle("hidden", Boolean(s.is_admin));
  }

  function renderAccountCard(acc) {
    const isSel = state.selectedIds.has(acc.account_id);
    const tone = statusTone(acc.status);
    const statusText = STATUS_LABELS[acc.status] || acc.status;
    const isRunning = acc.pid !== null;
    const dotClass = tone === "ok" ? "green" : tone === "err" ? "red" : tone === "warn" ? "amber" : "";
    const titleName = acc.alias || acc.display_name || acc.username || acc.account_id;
    const initial = escapeHtml((titleName[0] || "R").toUpperCase());
    const avatarHtml = acc.avatar_url
      ? `<img class="card-avatar" src="${escapeHtml(acc.avatar_url)}" alt="${escapeHtml(titleName)}" loading="lazy" draggable="false" />`
      : `<div class="card-avatar-fallback" aria-hidden="true">${initial}</div>`;

    const pidText = isRunning
      ? `PID ${acc.pid}${acc.window_visible ? "" : " (Tray)"}`
      : "ยังไม่เปิด";

    const moveBtnLabel = acc.enabled ? "← ปิดทำงาน" : "ทำงาน →";

    return `
    <article class="account-card ${isSel ? "selected" : ""} ${acc.enabled ? "" : "disabled-card"}" draggable="true" data-id="${escapeHtml(acc.account_id)}">
      <div class="card-top">
        <div class="card-identity">
          <span class="drag-grip" aria-hidden="true" title="ลากเพื่อย้ายฝั่ง">
            <svg width="12" height="14" viewBox="0 0 12 14" fill="currentColor">
              <circle cx="3" cy="2.5" r="1.2"/><circle cx="9" cy="2.5" r="1.2"/>
              <circle cx="3" cy="7" r="1.2"/><circle cx="9" cy="7" r="1.2"/>
              <circle cx="3" cy="11.5" r="1.2"/><circle cx="9" cy="11.5" r="1.2"/>
            </svg>
          </span>
          <input type="checkbox" class="checkbox-custom card-chk" data-action="select" data-id="${escapeHtml(acc.account_id)}" ${isSel ? "checked" : ""} aria-label="เลือก ${escapeHtml(titleName)}" />
          ${avatarHtml}
          <div class="card-names">
            <div class="card-display-row">
              <span class="card-name">${escapeHtml(titleName)}</span>
              <span class="status-dot ${dotClass}" aria-hidden="true"></span>
            </div>
            <div class="card-sub">@${escapeHtml(acc.username || "-")} · ${escapeHtml(acc.user_id || "-")}</div>
          </div>
        </div>
        <div class="card-top-actions">
          <button type="button" class="icon-btn ghost" data-action="launch" data-id="${escapeHtml(acc.account_id)}" title="รีจอยน์ / เปิดใหม่" aria-label="รีจอยน์ ${escapeHtml(titleName)}">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/></svg>
          </button>
          <button type="button" class="icon-btn ghost" data-action="edit" data-id="${escapeHtml(acc.account_id)}" title="แก้ไขบัญชี" aria-label="แก้ไข ${escapeHtml(titleName)}">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/></svg>
          </button>
        </div>
      </div>

      <div class="card-meta-row">
        <span class="place-badge">
          <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect width="18" height="14" x="3" y="5" rx="2"/><path d="M7 15h10"/></svg>
          ${escapeHtml(acc.place_id || "-")}
        </span>
        <span class="status-chip ${tone}">${escapeHtml(statusText)}</span>
      </div>

      <div class="card-watchdog-strip">
        <div class="strip-left" title="${escapeHtml(acc.last_event || "")}">
          <span class="pid-tag">${escapeHtml(pidText)}</span>
          <span class="strip-event">· ${escapeHtml(acc.last_event || "พร้อมทำงาน")}</span>
        </div>
        <div class="strip-right">
          <button type="button" class="mini-toggle" data-action="toggle-enabled" data-id="${escapeHtml(acc.account_id)}" aria-pressed="${acc.enabled ? "true" : "false"}" title="เปิด/ปิด Auto-Rejoin สำหรับบัญชีนี้">
            <span class="mini-dot" aria-hidden="true"></span>
            <span>Auto-Rejoin</span>
          </button>
        </div>
      </div>

      <div class="card-footer">
        <span class="card-time">${escapeHtml(formatRelativeTime(acc.last_used_at))} · รีจอยน์ ${Number(acc.rejoin_count || 0)}</span>
        <div class="card-footer-actions">
          <button type="button" class="btn-move-lane" data-action="move-lane" data-id="${escapeHtml(acc.account_id)}" data-target-enabled="${acc.enabled ? "false" : "true"}">${moveBtnLabel}</button>
          ${
            isRunning
              ? `<button type="button" class="btn-card-stop" data-action="kill" data-id="${escapeHtml(acc.account_id)}">
                  <svg width="11" height="11" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="4" y="4" width="16" height="16" rx="2"/></svg>
                  <span>ปิด</span>
                </button>`
              : `<button type="button" class="btn-card-launch" data-action="launch" data-id="${escapeHtml(acc.account_id)}">
                  <svg width="11" height="11" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><polygon points="6 4 20 12 6 20 6 4"/></svg>
                  <span>เปิด</span>
                </button>`
          }
          <button type="button" class="icon-btn ghost danger" data-action="delete" data-id="${escapeHtml(acc.account_id)}" title="ลบบัญชี" aria-label="ลบ ${escapeHtml(titleName)}">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"/><path d="M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"/></svg>
          </button>
        </div>
      </div>
    </article>`;
  }

  function renderCards(s) {
    if (state.draggingId !== null) {
      return; // Never interrupt active HTML5 drag-and-drop with polling rebuilds
    }
    const accounts = s.accounts || [];
    const board = $("board-lanes");
    const inactiveBox = $("lane-inactive-cards");
    const activeBox = $("lane-active-cards");
    const emptyEl = $("empty-state");

    // Clean stale selected IDs
    const validIds = new Set(accounts.map((a) => a.account_id));
    for (const sid of [...state.selectedIds]) {
      if (!validIds.has(sid)) state.selectedIds.delete(sid);
    }

    if (accounts.length === 0) {
      board.classList.add("hidden");
      emptyEl.classList.remove("hidden");
      const single = s.single || {};
      const chip = $("single-status-chip");
      chip.textContent = STATUS_LABELS[single.status] || single.status || "STOPPED";
      chip.className = `status-chip ${statusTone(single.status || "STOPPED")}`;
      const pidTxt = (single.pids || []).length ? `PID ${(single.pids || []).join(", ")}` : "ยังไม่มีหน้าต่าง Roblox";
      $("single-meta-text").textContent = `${pidTxt} • PlaceId ${single.place_id || s.config?.place_id || ""} • ${single.last_event || ""}`;
      updateSelectionUI([]);
      return;
    }

    emptyEl.classList.add("hidden");
    board.classList.remove("hidden");

    const visibleAccounts = getFilteredSortedAccounts(accounts);
    const inactiveAccounts = visibleAccounts.filter((a) => !a.enabled);
    const activeAccounts = visibleAccounts.filter((a) => Boolean(a.enabled));

    $("lane-inactive-count").textContent = String(inactiveAccounts.length);
    $("lane-active-count").textContent = String(activeAccounts.length);

    const sig = JSON.stringify({
      filter: state.filter,
      sort: state.sort,
      search: state.search,
      sel: [...state.selectedIds],
      items: visibleAccounts.map((a) => [
        a.account_id,
        a.label,
        a.username,
        a.user_id,
        a.enabled,
        a.status,
        a.pid,
        a.window_visible,
        a.place_id,
        a.rejoin_count,
        a.last_event,
        a.avatar_url,
        a.last_used_at,
      ]),
    });

    if (sig === state.lastCardsSig) {
      updateSelectionUI(visibleAccounts);
      return;
    }
    state.lastCardsSig = sig;

    inactiveBox.innerHTML = inactiveAccounts.length
      ? inactiveAccounts.map(renderAccountCard).join("")
      : `<div class="lane-empty-drop">ลากการ์ดบัญชีมาวางฝั่งนี้เพื่อปิดทำงาน</div>`;

    activeBox.innerHTML = activeAccounts.length
      ? activeAccounts.map(renderAccountCard).join("")
      : `<div class="lane-empty-drop">ลากการ์ดบัญชีมาวางฝั่งนี้เพื่อเปิด Auto-Rejoin</div>`;

    updateSelectionUI(visibleAccounts);
  }

  function updateSelectionUI(visibleAccounts) {
    const count = state.selectedIds.size;
    const pill = $("selected-count-pill");
    pill.textContent = `${count} ที่เลือก`;
    pill.classList.toggle("hidden", count === 0);
    $("btn-launch-selected").disabled = count === 0;

    const master = $("chk-select-all");
    if (!visibleAccounts || visibleAccounts.length === 0) {
      master.checked = false;
      master.indeterminate = false;
      return;
    }
    const selVis = visibleAccounts.filter((a) => state.selectedIds.has(a.account_id)).length;
    master.checked = selVis === visibleAccounts.length;
    master.indeterminate = selVis > 0 && selVis < visibleAccounts.length;
  }

  function hydrateSettingsForm(cfg) {
    if (!cfg) return;
    $("cfg-place-id").value = cfg.place_id ?? "";
    $("cfg-ps-url").value = cfg.private_server_url ?? "";
    $("cfg-disc-grace").value = cfg.disconnect_grace_sec ?? 12;
    $("cfg-tp-grace").value = cfg.teleport_grace_sec ?? 25;
    $("cfg-cooldown").value = cfg.relaunch_cooldown_sec ?? 45;
    $("cfg-stagger").value = cfg.launch_stagger_sec ?? 8;
    $("cfg-require-net").checked = Boolean(cfg.require_internet);
    $("cfg-autostart").checked = Boolean(cfg.auto_start_watchdog);
    $("cfg-multi-instance").checked = cfg.enable_multi_instance !== false;
    $("cfg-auto-tile").checked = Boolean(cfg.auto_tile_windows);
    state.settingsHydrated = true;
  }

  function renderLogs(logs) {
    const sig = String((logs || []).length) + ":" + (logs && logs.length ? logs[logs.length - 1] : "");
    if (sig === state.lastLogsSig) return;
    state.lastLogsSig = sig;
    const term = $("log-terminal");
    term.textContent = (logs || []).length ? logs.join("\n") : "ยังไม่มีบันทึกกิจกรรม";
    term.scrollTop = term.scrollHeight;
  }

  function applyState(s) {
    state.server = s;
    renderHeaderAndFooter(s);
    renderCards(s);
    renderLogs(s.logs || []);
    if (!state.settingsHydrated && s.config) {
      hydrateSettingsForm(s.config);
    }
  }

  async function fetchState() {
    try {
      const s = await api("/api/state");
      applyState(s);
    } catch (err) {
      console.error("Failed to fetch state:", err);
    }
  }

  // Drawer helpers
  function openDrawer(tab = "settings") {
    $("drawer-backdrop").classList.remove("hidden");
    $("side-drawer").classList.remove("hidden");
    switchDrawerTab(tab);
    if (tab === "settings" && state.server?.config) {
      hydrateSettingsForm(state.server.config);
    }
  }

  function closeDrawer() {
    $("drawer-backdrop").classList.add("hidden");
    $("side-drawer").classList.add("hidden");
  }

  function switchDrawerTab(tab) {
    document.querySelectorAll("[data-drawer-tab]").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.drawerTab === tab);
    });
    $("form-settings").classList.toggle("hidden", tab !== "settings");
    $("panel-logs").classList.toggle("hidden", tab !== "logs");
  }

  // Confirm Dialog
  function openConfirm(title, message, onConfirm) {
    $("confirm-title").textContent = title;
    $("confirm-message").textContent = message;
    state.confirmCallback = onConfirm;
    $("modal-confirm-backdrop").classList.remove("hidden");
    $("modal-confirm").classList.remove("hidden");
  }

  function closeConfirm() {
    state.confirmCallback = null;
    $("modal-confirm-backdrop").classList.add("hidden");
    $("modal-confirm").classList.add("hidden");
  }

  // Account Modal + Quick Login
  function stopQuickLoginPolling(cancelOnServer = true) {
    if (state.qlTimer) {
      clearTimeout(state.qlTimer);
      state.qlTimer = null;
    }
    if (cancelOnServer && state.qlSessionId) {
      const sid = state.qlSessionId;
      state.qlSessionId = null;
      api("/api/quick-login/cancel", { method: "POST", body: { session_id: sid } }).catch(() => {});
    } else {
      state.qlSessionId = null;
    }
  }

  async function startQuickLoginSession() {
    stopQuickLoginPolling(true);
    $("ql-code-display").textContent = "--- ---";
    const stEl = $("ql-status-text");
    stEl.className = "ql-status";
    stEl.textContent = "กำลังสร้างรหัส Quick Login...";
    try {
      const res = await api("/api/quick-login/start", { method: "POST", body: {} });
      state.qlSessionId = res.session_id;
      state.qlCode = res.code || "";
      state.qlConfirmUrl = res.confirm_url || state.qlConfirmUrl;
      const code = state.qlCode;
      $("ql-code-display").textContent = code.length === 6 ? `${code.slice(0, 3)} ${code.slice(3)}` : code;
      stEl.textContent = "รอการยืนยันจากบัญชี Roblox ของคุณ...";
      scheduleQuickLoginPoll();
    } catch (err) {
      stEl.className = "ql-status err";
      stEl.textContent = `สร้างรหัสไม่สำเร็จ: ${err.message}`;
    }
  }

  function scheduleQuickLoginPoll() {
    if (!state.qlSessionId) return;
    state.qlTimer = setTimeout(async () => {
      if (!state.qlSessionId) return;
      const sid = state.qlSessionId;
      try {
        const res = await api("/api/quick-login/poll", {
          method: "POST",
          body: {
            session_id: sid,
            alias: $("acc-alias").value.trim(),
            place_id: $("acc-place-override").value.trim(),
            private_server_url: $("acc-ps-override").value.trim(),
            existing_account_id: state.editingAccountId || "",
          },
        });
        const stEl = $("ql-status-text");
        if (res.status === "Saved") {
          state.qlSessionId = null;
          stEl.className = "ql-status ok";
          stEl.textContent = `บันทึก @${res.username} สำเร็จ!`;
          if (res.state) applyState(res.state);
          showToast(`บันทึกบัญชี @${res.username} สำเร็จ`, "ok");
          closeAccountModal(false);
          return;
        }
        if (res.status === "UserLinked") {
          stEl.className = "ql-status";
          stEl.textContent = `พบ @${res.account_name || "account"} — กรุณากดยืนยันใน Roblox...`;
        } else if (res.status === "Cancelled" || res.status === "CodeInvalid" || res.status === "Expired") {
          state.qlSessionId = null;
          stEl.className = "ql-status err";
          stEl.textContent = `รหัส ${res.status} — กด "สร้างรหัสใหม่"`;
          return;
        }
        scheduleQuickLoginPoll();
      } catch (err) {
        const stEl = $("ql-status-text");
        stEl.className = "ql-status err";
        stEl.textContent = `ตรวจสอบสถานะไม่สำเร็จ: ${err.message}`;
        state.qlSessionId = null;
      }
    }, 2000);
  }

  function switchAccountModalTab(tab) {
    state.accModalTab = tab;
    document.querySelectorAll("[data-acc-tab]").forEach((btn) => {
      const active = btn.dataset.accTab === tab;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });
    $("acc-panel-quick").classList.toggle("hidden", tab !== "quick");
    $("acc-panel-cookie").classList.toggle("hidden", tab !== "cookie");
    if (tab === "quick" && !state.qlSessionId) {
      startQuickLoginSession();
    } else if (tab !== "quick") {
      stopQuickLoginPolling(true);
    }
  }

  function openAccountModal(account = null, defaultTab = null) {
    state.editingAccountId = account ? account.account_id : null;
    $("modal-account-title").textContent = account ? `แก้ไขบัญชี: ${account.alias || account.username}` : "เพิ่มบัญชี Roblox";
    $("acc-alias").value = account ? account.alias || "" : "";
    $("acc-place-override").value = account ? account.place_id_override || "" : "";
    $("acc-ps-override").value = account ? account.private_server_override || "" : "";
    $("acc-cookie-input").value = "";
    $("acc-cookie-input").type = "password";
    $("btn-toggle-cookie-vis").textContent = "แสดง";
    $("lbl-acc-cookie").textContent = account ? "Cookie ใหม่ (เว้นว่างหากไม่เปลี่ยน)" : ".ROBLOSECURITY Cookie";
    $("acc-enabled").checked = account ? Boolean(account.enabled) : true;
    $("acc-cookie-error").classList.add("hidden");

    $("modal-account-backdrop").classList.remove("hidden");
    $("modal-account").classList.remove("hidden");
    switchAccountModalTab(defaultTab || (account ? "cookie" : "quick"));
  }

  function closeAccountModal(cancelQl = true) {
    stopQuickLoginPolling(cancelQl);
    $("modal-account-backdrop").classList.add("hidden");
    $("modal-account").classList.add("hidden");
    state.editingAccountId = null;
  }

  // Event bindings
  function bindEvents() {
    $("btn-refresh").addEventListener("click", async () => {
      try {
        const s = await api("/api/refresh", { method: "POST", body: {} });
        applyState(s);
        showToast("อัปเดตสถานะแล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-multi-toggle").addEventListener("click", async () => {
      const s = state.server;
      if (!s) return;
      if (s.multi_lock_status === "BLOCKED") {
        openConfirm(
          "ปลดล็อกหลายอินสแตนซ์",
          "Roblox ที่เปิดค้างอยู่กำลังถือตัวล็อกอยู่ ต้องการปิด Roblox ทั้งหมดตอนนี้เพื่อปลดล็อกหลายจอหรือไม่?",
          async () => {
            const res = await api("/api/multi-lock", { method: "POST", body: { action: "unlock" } });
            if (res.state) applyState(res.state);
            showToast(res.detail || "อัปเดตตัวล็อกหลายจอแล้ว", res.status === "BLOCKED" ? "err" : "ok");
          }
        );
        return;
      }
      const nextEnabled = !(s.multi_lock_status === "ACTIVE" || s.multi_lock_status === "SHARED");
      try {
        const res = await api("/api/multi-lock", { method: "POST", body: { enabled: nextEnabled } });
        if (res.state) applyState(res.state);
        showToast(nextEnabled ? "เปิดโหมดหลายอินสแตนซ์แล้ว" : "ปิดโหมดหลายอินสแตนซ์แล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-rejoin-toggle").addEventListener("click", async () => {
      const running = Boolean(state.server?.running);
      try {
        const s = await api(running ? "/api/watchdog/stop" : "/api/watchdog/start", { method: "POST", body: {} });
        applyState(s.state || s);
        showToast(running ? "หยุด Auto-Rejoin Watchdog แล้ว" : "เปิด Auto-Rejoin Watchdog แล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-add-account").addEventListener("click", () => openAccountModal(null, "quick"));
    $("btn-empty-add").addEventListener("click", () => openAccountModal(null, "quick"));

    $("btn-single-rejoin").addEventListener("click", async () => {
      try {
        await api("/api/watchdog/rejoin-all", { method: "POST", body: {} });
        showToast("ส่งคำสั่งรีจอยน์เดี่ยวแล้ว", "ok");
        setTimeout(fetchState, 600);
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    // Search & filter & sort
    const searchEl = $("input-search");
    searchEl.addEventListener("input", () => {
      state.search = searchEl.value;
      $("btn-clear-search").classList.toggle("hidden", !state.search);
      if (state.server) renderCards(state.server);
    });
    $("btn-clear-search").addEventListener("click", () => {
      searchEl.value = "";
      state.search = "";
      $("btn-clear-search").classList.add("hidden");
      if (state.server) renderCards(state.server);
      searchEl.focus();
    });

    document.querySelectorAll(".filter-tab").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.filter = btn.dataset.filter;
        document.querySelectorAll(".filter-tab").forEach((b) => {
          const act = b === btn;
          b.classList.toggle("active", act);
          b.setAttribute("aria-selected", act ? "true" : "false");
        });
        if (state.server) renderCards(state.server);
      });
    });

    $("select-sort").addEventListener("change", (e) => {
      state.sort = e.target.value;
      if (state.server) renderCards(state.server);
    });

    // Batch selection & queue launch
    $("chk-select-all").addEventListener("change", (e) => {
      const accounts = getFilteredSortedAccounts(state.server?.accounts || []);
      if (e.target.checked) {
        for (const a of accounts) state.selectedIds.add(a.account_id);
      } else {
        for (const a of accounts) state.selectedIds.delete(a.account_id);
      }
      if (state.server) renderCards(state.server);
    });

    $("btn-launch-selected").addEventListener("click", async () => {
      const ids = [...state.selectedIds];
      if (!ids.length) return;
      const targetOverride = $("input-target-override").value.trim();
      try {
        const res = await api("/api/accounts/launch-selected", {
          method: "POST",
          body: { account_ids: ids, target_override: targetOverride },
        });
        if (res.state) applyState(res.state);
        showToast(`กำลังเปิด ${ids.length} บัญชีตามคิว...`, "ok");
        setTimeout(fetchState, 600);
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-tile-windows").addEventListener("click", async () => {
      try {
        const res = await api("/api/tile-windows", { method: "POST", body: {} });
        showToast(`จัดเรียงหน้าต่าง ${res.tiled || 0} จอแล้ว`, "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    async function moveAccountLane(acc, targetEnabled) {
      if (Boolean(acc.enabled) === Boolean(targetEnabled)) return;
      const res = await api(`/api/accounts/${encodeURIComponent(acc.account_id)}`, {
        method: "PUT",
        body: { enabled: targetEnabled, kill_if_running: !targetEnabled },
      });
      if (res.state) applyState(res.state);
      const name = acc.alias || acc.username || acc.account_id;
      showToast(
        targetEnabled ? `ย้าย ${name} ไปฝั่งทำงานแล้ว` : `ย้าย ${name} ไปปิดทำงานและปิดหน้าต่างแล้ว`,
        "ok"
      );
    }

    $("btn-enable-all").addEventListener("click", async () => {
      try {
        const res = await api("/api/accounts/bulk-enabled", {
          method: "POST",
          body: { enabled: true, kill_if_running: false },
        });
        if (res.state) applyState(res.state);
        showToast("ย้ายทุกบัญชีไปฝั่งทำงานแล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-disable-all").addEventListener("click", async () => {
      try {
        const res = await api("/api/accounts/bulk-enabled", {
          method: "POST",
          body: { enabled: false, kill_if_running: true },
        });
        if (res.state) applyState(res.state);
        showToast("ย้ายทุกบัญชีไปปิดทำงานและปิดหน้าต่างแล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    // Drag-and-drop split board handlers
    const boardEl = $("board-lanes");
    function clearDragHighlight() {
      $("zone-inactive").classList.remove("drag-over-inactive");
      $("zone-active").classList.remove("drag-over-active");
    }

    boardEl.addEventListener("dragstart", (e) => {
      const card = e.target.closest(".account-card");
      if (!card) return;
      if (e.target.closest("button, input, select, a")) {
        e.preventDefault();
        return;
      }
      const accId = card.dataset.id;
      if (!accId) return;
      state.draggingId = accId;
      card.classList.add("dragging");
      if (e.dataTransfer) {
        e.dataTransfer.setData("text/plain", accId);
        e.dataTransfer.effectAllowed = "move";
      }
    });

    boardEl.addEventListener("dragend", () => {
      state.draggingId = null;
      clearDragHighlight();
      document.querySelectorAll(".account-card.dragging").forEach((el) => el.classList.remove("dragging"));
      if (state.server) renderCards(state.server);
    });

    document.querySelectorAll(".board-lane").forEach((lane) => {
      lane.addEventListener("dragover", (e) => {
        e.preventDefault();
        if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
        const isAct = lane.dataset.zone === "active";
        lane.classList.add(isAct ? "drag-over-active" : "drag-over-inactive");
      });

      lane.addEventListener("dragleave", (e) => {
        if (!lane.contains(e.relatedTarget)) {
          lane.classList.remove("drag-over-active", "drag-over-inactive");
        }
      });

      lane.addEventListener("drop", async (e) => {
        e.preventDefault();
        const accId = (e.dataTransfer && e.dataTransfer.getData("text/plain")) || state.draggingId;
        state.draggingId = null;
        clearDragHighlight();
        if (!accId) return;
        const acc = (state.server?.accounts || []).find((a) => a.account_id === accId);
        if (!acc) return;
        const targetEnabled = lane.dataset.zone === "active";
        try {
          await moveAccountLane(acc, targetEnabled);
        } catch (err) {
          showToast(err.message, "err");
        }
      });
    });

    // Card delegated actions
    boardEl.addEventListener("click", async (e) => {
      const target = e.target.closest("[data-action]");
      if (!target) return;
      const action = target.dataset.action;
      const accId = target.dataset.id;
      const acc = (state.server?.accounts || []).find((a) => a.account_id === accId);
      if (!acc) return;

      if (action === "select") {
        if (target.checked) state.selectedIds.add(accId);
        else state.selectedIds.delete(accId);
        if (state.server) renderCards(state.server);
        return;
      }

      if (action === "edit") {
        openAccountModal(acc, "cookie");
        return;
      }

      if (action === "move-lane") {
        const targetEnabled = target.dataset.targetEnabled === "true";
        try {
          await moveAccountLane(acc, targetEnabled);
        } catch (err) {
          showToast(err.message, "err");
        }
        return;
      }

      if (action === "launch") {
        const targetOverride = $("input-target-override").value.trim();
        try {
          const res = await api(`/api/accounts/${encodeURIComponent(accId)}/launch`, {
            method: "POST",
            body: { target_override: targetOverride },
          });
          if (res.state) applyState(res.state);
          showToast(`กำลังเปิด ${acc.alias || acc.username}...`, "ok");
          setTimeout(fetchState, 600);
        } catch (err) {
          showToast(err.message, "err");
        }
        return;
      }

      if (action === "kill") {
        try {
          const res = await api(`/api/accounts/${encodeURIComponent(accId)}/kill`, { method: "POST", body: {} });
          if (res.state) applyState(res.state);
          showToast(`ปิดหน้าต่าง ${acc.alias || acc.username} และย้ายไปปิดทำงานแล้ว`, "ok");
        } catch (err) {
          showToast(err.message, "err");
        }
        return;
      }

      if (action === "toggle-enabled") {
        try {
          await moveAccountLane(acc, !acc.enabled);
        } catch (err) {
          showToast(err.message, "err");
        }
        return;
      }

      if (action === "delete") {
        openConfirm("ลบบัญชี", `ต้องการลบ "${acc.alias || acc.username}" ออกจากรายการหรือไม่?`, async () => {
          const res = await api(`/api/accounts/${encodeURIComponent(accId)}`, { method: "DELETE" });
          state.selectedIds.delete(accId);
          if (res.state) applyState(res.state);
          showToast(`ลบบัญชี ${acc.alias || acc.username} แล้ว`, "ok");
        });
      }
    });

    // Bottom bar & Drawer
    $("btn-open-settings").addEventListener("click", () => openDrawer("settings"));
    $("btn-open-logs").addEventListener("click", () => openDrawer("logs"));
    $("btn-close-drawer").addEventListener("click", closeDrawer);
    $("drawer-backdrop").addEventListener("click", closeDrawer);
    document.querySelectorAll("[data-drawer-tab]").forEach((btn) => {
      btn.addEventListener("click", () => switchDrawerTab(btn.dataset.drawerTab));
    });

    $("form-settings").addEventListener("submit", async (e) => {
      e.preventDefault();
      try {
        const res = await api("/api/settings", {
          method: "POST",
          body: {
            place_id: $("cfg-place-id").value.trim(),
            private_server_url: $("cfg-ps-url").value.trim(),
            disconnect_grace_sec: Number($("cfg-disc-grace").value),
            teleport_grace_sec: Number($("cfg-tp-grace").value),
            relaunch_cooldown_sec: Number($("cfg-cooldown").value),
            launch_stagger_sec: Number($("cfg-stagger").value),
            require_internet: $("cfg-require-net").checked,
            auto_start_watchdog: $("cfg-autostart").checked,
            enable_multi_instance: $("cfg-multi-instance").checked,
            auto_tile_windows: $("cfg-auto-tile").checked,
          },
        });
        if (res.state) applyState(res.state);
        showToast("บันทึกการตั้งค่า Auto-Rejoin แล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-rejoin-all-drawer").addEventListener("click", async () => {
      try {
        await api("/api/watchdog/rejoin-all", { method: "POST", body: {} });
        showToast("ส่งคำสั่งรีจอยน์ทุกบัญชีแล้ว", "ok");
        setTimeout(fetchState, 600);
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-copy-luau").addEventListener("click", async () => {
      try {
        const res = await api("/api/luau");
        await navigator.clipboard.writeText(res.content || "");
        showToast("คัดลอก auto_reconnect.lua ลงคลิปบอร์ดแล้ว", "ok");
      } catch (err) {
        showToast(`คัดลอกไม่สำเร็จ: ${err.message}`, "err");
      }
    });

    $("btn-run-admin").addEventListener("click", async () => {
      try {
        await api("/api/run-as-admin", { method: "POST", body: {} });
        showToast("กำลังเปิดแอปใหม่ด้วยสิทธิ์ Admin...", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-clear-logs").addEventListener("click", async () => {
      try {
        await api("/api/logs/clear", { method: "POST", body: {} });
        state.lastLogsSig = "";
        renderLogs([]);
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    // Account Modal events
    $("btn-close-account-modal").addEventListener("click", () => closeAccountModal(true));
    $("modal-account-backdrop").addEventListener("click", () => closeAccountModal(true));
    $("btn-cancel-cookie").addEventListener("click", () => closeAccountModal(true));

    document.querySelectorAll("[data-acc-tab]").forEach((btn) => {
      btn.addEventListener("click", () => switchAccountModalTab(btn.dataset.accTab));
    });

    $("btn-toggle-cookie-vis").addEventListener("click", () => {
      const inp = $("acc-cookie-input");
      const show = inp.type === "password";
      inp.type = show ? "text" : "password";
      $("btn-toggle-cookie-vis").textContent = show ? "ซ่อน" : "แสดง";
    });

    $("btn-ql-copy").addEventListener("click", async () => {
      if (!state.qlCode) return;
      try {
        await navigator.clipboard.writeText(state.qlCode);
        showToast(`คัดลอกรหัส ${state.qlCode} แล้ว`, "ok");
      } catch {
        showToast("คัดลอกรหัสไม่สำเร็จ", "err");
      }
    });

    $("btn-ql-open-web").addEventListener("click", () => {
      window.open(state.qlConfirmUrl, "_blank", "noopener");
    });

    $("btn-ql-new").addEventListener("click", () => startQuickLoginSession());

    $("acc-panel-cookie").addEventListener("submit", async (e) => {
      e.preventDefault();
      const errBox = $("acc-cookie-error");
      errBox.classList.add("hidden");
      const saveBtn = $("btn-save-cookie");
      saveBtn.disabled = true;
      saveBtn.textContent = "กำลังตรวจสอบ...";

      try {
        const payload = {
          alias: $("acc-alias").value.trim(),
          place_id: $("acc-place-override").value.trim(),
          private_server_url: $("acc-ps-override").value.trim(),
          enabled: $("acc-enabled").checked,
          cookie: $("acc-cookie-input").value.trim(),
        };
        let res;
        if (state.editingAccountId) {
          res = await api(`/api/accounts/${encodeURIComponent(state.editingAccountId)}`, {
            method: "PUT",
            body: payload,
          });
        } else {
          res = await api("/api/accounts", { method: "POST", body: payload });
        }
        if (res.state) applyState(res.state);
        showToast(state.editingAccountId ? "บันทึกการแก้ไขบัญชีแล้ว" : "เพิ่มบัญชีสำเร็จ", "ok");
        closeAccountModal(true);
      } catch (err) {
        errBox.textContent = err.message;
        errBox.classList.remove("hidden");
      } finally {
        saveBtn.disabled = false;
        saveBtn.textContent = "บันทึกบัญชี";
      }
    });

    // Confirm dialog events
    $("btn-close-confirm").addEventListener("click", closeConfirm);
    $("btn-confirm-cancel").addEventListener("click", closeConfirm);
    $("modal-confirm-backdrop").addEventListener("click", closeConfirm);
    $("btn-confirm-ok").addEventListener("click", async () => {
      const cb = state.confirmCallback;
      closeConfirm();
      if (cb) {
        try {
          await cb();
        } catch (err) {
          showToast(err.message, "err");
        }
      }
    });

    // Keyboard shortcuts
    document.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        $("input-search").focus();
      } else if (e.key === "Escape") {
        if (!$("modal-confirm").classList.contains("hidden")) closeConfirm();
        else if (!$("modal-account").classList.contains("hidden")) closeAccountModal(true);
        else if (!$("side-drawer").classList.contains("hidden")) closeDrawer();
      }
    });

    // Window lifecycle heartbeat & clean shutdown beacon
    window.addEventListener("beforeunload", () => {
      if (navigator.sendBeacon) {
        navigator.sendBeacon(`/api/window-closing?token=${encodeURIComponent(APP_TOKEN)}`);
      }
    });
  }

  function init() {
    bindEvents();
    fetchState();
    setInterval(fetchState, 2000);
    setInterval(() => {
      api("/api/heartbeat", { method: "POST", body: {} }).catch(() => {});
    }, 5000);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
