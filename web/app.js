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

  const I18N = {
    th: {
      appTitle: "บัญชี Roblox",
      appSubtitle: "เปิดเซสชัน Roblox แยกกันพร้อม Auto-Rejoin อัตโนมัติ",
      multiInstance: "หลายอินสแตนซ์",
      addAccount: "เพิ่มบัญชี",
      filterAll: "ทั้งหมด",
      filterRunning: "กำลังทำงาน",
      filterIdle: "ว่าง",
      filterAttention: "ต้องตรวจสอบ",
      sortRecent: "ใช้ล่าสุด",
      sortName: "ชื่อ A–Z",
      sortStatus: "สถานะ",
      selectQueue: "เลือกบัญชีเพื่อเข้าคิวเปิด",
      launchSelected: "เปิดบัญชีที่เลือก",
      tileWindows: "จัดเรียงจอ",
      laneInactive: "ปิดทำงาน",
      laneInactiveSub: "ลากการ์ดมาที่นี่เพื่อหยุดพัก — Auto-Rejoin จะไม่เปิดหรือรีจอยน์ซ้ำ",
      enableAll: "เปิดทั้งหมด →",
      laneActive: "ทำงาน",
      laneActiveSub: "Auto-Rejoin เฝ้าดูและเปิด/รีจอยน์แยกหน้าต่างอัตโนมัติ",
      disableAll: "← พักทั้งหมด",
      emptyTitle: "ยังไม่มีบัญชีในรายการ Multi-Account",
      emptyDesc: "เพิ่มบัญชีด้วย Quick Login (รหัส 6 หลัก) หรือ Cookie เพื่อเปิดหลายจอพร้อมกัน และให้ Watchdog รีจอยน์แยกทีละจออัตโนมัติ",
      emptyAddBtn: "เพิ่มบัญชีด้วย Quick Login",
      openWizardBtn: "ตัวช่วยตั้งค่าเริ่มต้น",
      singleModeTitle: "โหมดเดี่ยว (Single-Account Watchdog)",
      singleRejoinBtn: "รีจอยน์เดี่ยวทันที",
      logsTab: "บันทึกการทำงาน",
      appearanceTab: "ปรับแต่ง & จอ",
      settingsTab: "ตั้งค่า Auto-Rejoin",
      drawerTabSettings: "เกม & รีจอยน์",
      drawerTabAppearance: "ปรับแต่ง & จอ",
      drawerTabAlerts: "แจ้งเตือน",
      drawerTabLogs: "บันทึก",
      gameLibraryTitle: "คลังเกมโปรด (เลือกแยกต่อบัญชีได้)",
      lookupBtn: "ดึงข้อมูล",
      addToLibrary: "เพิ่มเข้าคลัง",
      globalPlaceLabel: "Place ID เป้าหมายหลัก (ค่าเริ่มต้น)",
      globalPsLabel: "Private Server URL หรือ Code (ค่าเริ่มต้น)",
      discGraceLabel: "รอหลังหลุด (วินาที)",
      tpGraceLabel: "รอระหว่างเทเลพอร์ต (วินาที)",
      cooldownLabel: "คูลดาวน์รีจอยน์ (วินาที)",
      staggerLabel: "หน่วงคิวเปิดจอ (วินาที)",
      swRequireNet: "ตรวจสอบอินเทอร์เน็ตก่อนรีจอยน์",
      swAutostart: "เปิด Auto-Rejoin อัตโนมัติเมื่อเปิดแอป",
      swMultiInstance: "ปลดล็อกเปิดหลายอินสแตนซ์อัตโนมัติ",
      swAutoTile: "จัดเรียงหน้าต่างอัตโนมัติเมื่อเข้าเกม",
      rejoinAllBtn: "รีจอยน์ทุกบัญชีตอนนี้",
      copyLuauBtn: "คัดลอก Luau",
      runAdminBtn: "เปิดแบบ Admin",
      saveSettingsBtn: "บันทึกการตั้งค่า",
      languageLabel: "ภาษาของแอป (Language)",
      densityLabel: "ความหนาแน่นมุมมอง (View Density)",
      themeLabel: "โทนสีเน้น (Accent Theme)",
      windowLayoutTitle: "จัดวางหน้าต่าง Roblox (Window Layout)",
      monitorLabel: "หน้าจอเป้าหมาย (Monitor)",
      layoutModeLabel: "รูปแบบการจัดเรียง",
      tileNowBtn: "จัดเรียงจอทันที",
      saveAppearanceBtn: "บันทึกการปรับแต่ง",
      backupTitle: "ตั้งค่าเริ่มต้น & สำรองข้อมูล (ไม่รวม Cookie)",
      exportCfgBtn: "Export ตั้งค่า",
      importCfgBtn: "Import ตั้งค่า",
      discordTitle: "แจ้งเตือนผ่าน Discord Webhook",
      discordHint: "ส่งข้อความเข้า Discord อัตโนมัติเมื่อไอดีหลุด/รีจอยน์, Cookie หมดอายุ, หรือครบจำนวนรีจอยน์สูงสุด",
      testWebhookBtn: "ทดสอบส่งแจ้งเตือน",
      saveWebhookBtn: "บันทึก Webhook",
      logsHint: "อัปเดตสดอัตโนมัติทุก 2 วินาที",
      copyLogsBtn: "คัดลอก",
      clearLogsBtn: "ล้างบันทึก",
      tabQuickLogin: "Quick Login (6 หลัก)",
      tabCookie: "Cookie / ข้อมูล",
      tabPolicy: "ตั้งค่าเกม & รีจอยน์",
      accAliasLabel: "ชื่อเรียก / Alias (ไม่บังคับ)",
      accGroupLabel: "กลุ่ม / Tag (ไม่บังคับ)",
      accEnabledLabel: "เปิดใช้งานใน Auto-Rejoin Watchdog",
      accPresetLabel: "เลือกเกมจากคลัง",
      accJoinModeLabel: "โหมดเข้าเซิร์ฟเวอร์",
      searchPlaceholder: "ค้นหาบัญชีหรือชื่อเกม...",
      targetPlaceholder: "กำหนดเป้าหมายแทน · Place ID หรือ URL เกม",
      runningCount: "กำลังทำงาน",
      rejoinOn: "Auto-Rejoin: เปิด",
      rejoinOff: "Auto-Rejoin",
      footerRejoinOn: "Auto-Rejoin: เฝ้าดูอยู่",
      footerRejoinOff: "Auto-Rejoin: ปิดอยู่",
      allGroups: "ทุกกลุ่ม",
      moveToActive: "ทำงาน →",
      moveToInactive: "← ปิดทำงาน",
      btnLaunch: "เปิด",
      btnKill: "ปิด",
      refreshQl: "ต่ออายุ Quick Login",
      customGameOpt: "กำหนดเอง (Custom Place ID)",
    },
    en: {
      appTitle: "Roblox Accounts",
      appSubtitle: "Isolated multi-account sessions with automatic per-window rejoin",
      multiInstance: "Multi-Instance",
      addAccount: "Add Account",
      filterAll: "All",
      filterRunning: "Running",
      filterIdle: "Idle",
      filterAttention: "Attention",
      sortRecent: "Recently Used",
      sortName: "Name A–Z",
      sortStatus: "Status",
      selectQueue: "Select accounts to queue",
      launchSelected: "Launch Selected",
      tileWindows: "Tile Windows",
      laneInactive: "Inactive",
      laneInactiveSub: "Drop cards here to pause — Auto-Rejoin will not relaunch",
      enableAll: "Enable All →",
      laneActive: "Active",
      laneActiveSub: "Auto-Rejoin monitors and restarts crashed/disconnected windows",
      disableAll: "← Pause All",
      emptyTitle: "No accounts configured yet",
      emptyDesc: "Add accounts via 6-digit Quick Login or Cookie to run multiple windows with isolated per-PID Auto-Rejoin.",
      emptyAddBtn: "Add via Quick Login",
      openWizardBtn: "Run Setup Wizard",
      singleModeTitle: "Single-Account Watchdog Mode",
      singleRejoinBtn: "Rejoin Now",
      logsTab: "Activity Log",
      appearanceTab: "Appearance & Layout",
      settingsTab: "Auto-Rejoin Settings",
      drawerTabSettings: "Games & Rejoin",
      drawerTabAppearance: "Appearance",
      drawerTabAlerts: "Alerts",
      drawerTabLogs: "Logs",
      gameLibraryTitle: "Game Presets (Assignable Per Account)",
      lookupBtn: "Lookup",
      addToLibrary: "Add Preset",
      globalPlaceLabel: "Default Target Place ID",
      globalPsLabel: "Default Private Server URL or Code",
      discGraceLabel: "Disconnect Grace (s)",
      tpGraceLabel: "Teleport Grace (s)",
      cooldownLabel: "Relaunch Cooldown (s)",
      staggerLabel: "Launch Stagger (s)",
      swRequireNet: "Require internet check before rejoin",
      swAutostart: "Auto-start Watchdog on launch",
      swMultiInstance: "Unlock multi-instance automatically",
      swAutoTile: "Auto-tile windows on game join",
      rejoinAllBtn: "Rejoin All Now",
      copyLuauBtn: "Copy Luau",
      runAdminBtn: "Run as Admin",
      saveSettingsBtn: "Save Settings",
      languageLabel: "Language",
      densityLabel: "View Density",
      themeLabel: "Accent Theme",
      windowLayoutTitle: "Roblox Window Layout",
      monitorLabel: "Target Monitor",
      layoutModeLabel: "Arrangement Mode",
      tileNowBtn: "Tile Windows Now",
      saveAppearanceBtn: "Save Appearance",
      backupTitle: "Setup & Backup (Excludes Cookies)",
      exportCfgBtn: "Export Config",
      importCfgBtn: "Import Config",
      discordTitle: "Discord Webhook Alerts",
      discordHint: "Send automatic embeds when an account disconnects, relaunches, hits max retries, or cookie expires.",
      testWebhookBtn: "Send Test Alert",
      saveWebhookBtn: "Save Webhook",
      logsHint: "Auto-refreshes every 2s",
      copyLogsBtn: "Copy",
      clearLogsBtn: "Clear",
      tabQuickLogin: "Quick Login (6-Digit)",
      tabCookie: "Cookie / Info",
      tabPolicy: "Game & Rejoin Policy",
      accAliasLabel: "Alias (optional)",
      accGroupLabel: "Group Tag (optional)",
      accEnabledLabel: "Enabled in Auto-Rejoin Watchdog",
      accPresetLabel: "Game Preset",
      accJoinModeLabel: "Server Join Mode",
      searchPlaceholder: "Search accounts or games...",
      targetPlaceholder: "Target override · Place ID or Game URL",
      runningCount: "Running",
      rejoinOn: "Auto-Rejoin: ON",
      rejoinOff: "Auto-Rejoin",
      footerRejoinOn: "Auto-Rejoin: Active",
      footerRejoinOff: "Auto-Rejoin: Stopped",
      allGroups: "All Groups",
      moveToActive: "Activate →",
      moveToInactive: "← Pause",
      btnLaunch: "Launch",
      btnKill: "Close",
      refreshQl: "Refresh Quick Login",
      customGameOpt: "Custom Place ID",
    },
  };

  const STATUS_LABELS = {
    th: {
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
    },
    en: {
      IN_GAME: "In Game",
      TELEPORTING: "Teleporting",
      JOINING: "Joining",
      LAUNCHING: "Launching",
      QUEUED: "Queued",
      COOLDOWN: "Cooldown",
      TRAY_ONLY: "Tray Only",
      DISCONNECTED: "Disconnected",
      HOME_APP: "Home App",
      NOT_RUNNING: "Closed / Crashed",
      NEED_ADMIN: "Need Admin",
      AUTH_ERROR: "Cookie Expired",
      OFFLINE: "Offline",
      STOPPED: "Idle",
      DISABLED: "Paused",
      UNKNOWN: "Checking",
      PARTIAL: "Partial",
      ACTIVE: "Active",
    },
  };

  const state = {
    server: null,
    lang: "th",
    density: "card",
    theme: "emerald",
    appearanceDirty: false,
    search: "",
    filter: "all",
    groupFilter: "",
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
    lookedUpGame: null,
    wizardStep: 1,
    wizardDismissed: false,
    wizardGame: { place_id: "8304191830", name: "Anime Adventures", universe_id: "3183403065", icon_url: "" },
  };

  const $ = (id) => document.getElementById(id);

  function t(key) {
    return (I18N[state.lang] && I18N[state.lang][key]) || I18N.th[key] || key;
  }

  function statusLabel(st) {
    return (STATUS_LABELS[state.lang] && STATUS_LABELS[state.lang][st]) || STATUS_LABELS.th[st] || st;
  }

  function applyLanguage(lang) {
    state.lang = lang === "en" ? "en" : "th";
    document.documentElement.lang = state.lang;
    document.querySelectorAll("[data-i18n]").forEach((el) => {
      const k = el.dataset.i18n;
      if (k) el.textContent = t(k);
    });
    $("input-search").placeholder = t("searchPlaceholder");
    $("input-target-override").placeholder = t("targetPlaceholder");
    state.lastCardsSig = "";
    if (state.server) {
      renderHeaderAndFooter(state.server);
      renderCards(state.server);
    }
  }

  function applyAppearance(cfg) {
    const theme = cfg?.accent_theme || state.theme || "emerald";
    const density = cfg?.view_density || state.density || "card";
    const lang = cfg?.language || state.lang || "th";
    state.theme = theme;
    state.density = density;
    document.body.dataset.theme = theme;
    document.body.dataset.density = density;
    if (lang !== state.lang) applyLanguage(lang);

    document.querySelectorAll("[data-density-opt]").forEach((b) => {
      b.classList.toggle("active", b.dataset.densityOpt === density);
    });
    document.querySelectorAll("[data-theme-opt]").forEach((b) => {
      b.classList.toggle("active", b.dataset.themeOpt === theme);
    });
  }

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
    if (!epochSec || epochSec <= 0) return state.lang === "en" ? "Never" : "ยังไม่เคยเปิด";
    const diff = Math.max(0, Math.floor(Date.now() / 1000 - epochSec));
    if (state.lang === "en") {
      if (diff < 60) return "Just now";
      if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
      if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
      return `${Math.floor(diff / 86400)}d ago`;
    }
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
    while (stack.children.length >= 3) {
      stack.firstElementChild.remove();
    }
    const el = document.createElement("div");
    el.className = `toast ${tone === "ok" ? "ok" : tone === "err" ? "err" : ""}`;
    el.textContent = message;
    stack.appendChild(el);
    setTimeout(() => el.remove(), 3000);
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
      if (state.groupFilter && (acc.group_tag || "") !== state.groupFilter) {
        return false;
      }
      if (q) {
        const hay = `${acc.label} ${acc.username} ${acc.display_name} ${acc.user_id} ${acc.place_id} ${acc.game_name} ${acc.group_tag}`.toLowerCase();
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

    const rejoinBtn = $("btn-rejoin-toggle");
    const rejoinDot = $("rejoin-status-dot");
    rejoinBtn.setAttribute("aria-pressed", s.running ? "true" : "false");
    rejoinDot.className = `status-dot ${s.running ? "green" : ""}`;
    $("rejoin-pill-text").textContent = s.running ? t("rejoinOn") : t("rejoinOff");

    const counts = { all: accounts.length, running: 0, idle: 0, attention: 0 };
    const groups = new Set();
    for (const acc of accounts) {
      counts[categorizeAccount(acc)] += 1;
      if (acc.group_tag) groups.add(acc.group_tag);
    }
    $("cnt-all").textContent = String(counts.all);
    $("cnt-running").textContent = String(counts.running);
    $("cnt-idle").textContent = String(counts.idle);
    $("cnt-attention").textContent = String(counts.attention);

    const groupWrap = $("group-filter-wrap");
    const groupSel = $("select-group-filter");
    if (groups.size > 0) {
      groupWrap.classList.remove("hidden");
      const currentVal = state.groupFilter;
      const opts = [`<option value="">${escapeHtml(t("allGroups"))}</option>`];
      for (const g of [...groups].sort()) {
        opts.push(`<option value="${escapeHtml(g)}" ${g === currentVal ? "selected" : ""}>${escapeHtml(g)}</option>`);
      }
      groupSel.innerHTML = opts.join("");
    } else {
      groupWrap.classList.add("hidden");
      state.groupFilter = "";
    }

    const runningPids = (s.all_pids || []).length;
    const footerDot = $("footer-running-dot");
    footerDot.className = `status-dot ${runningPids > 0 ? "green" : ""}`;
    $("footer-running-text").textContent = `${t("runningCount")} ${runningPids}`;
    $("footer-rejoin-text").textContent = s.running ? t("footerRejoinOn") : t("footerRejoinOff");
    $("footer-version").textContent = s.roblox_version || "unknown";

    const privBadge = $("footer-priv-badge");
    privBadge.textContent = s.is_admin ? "ADMIN" : "STANDARD";
    privBadge.className = `priv-badge ${s.is_admin ? "admin" : ""}`;
    $("btn-run-admin").classList.toggle("hidden", Boolean(s.is_admin));
  }

  function buildGameOptionsHtml(acc, presets) {
    const opts = [];
    let matchedAny = false;
    for (const p of presets) {
      const selected =
        (acc.game_preset_id && acc.game_preset_id === p.preset_id) ||
        (!acc.game_preset_id && !acc.place_id_override && p.place_id === acc.place_id);
      if (selected) matchedAny = true;
      opts.push(
        `<option value="${escapeHtml(p.preset_id)}" ${selected ? "selected" : ""}>${escapeHtml(p.name)} (${escapeHtml(p.place_id)})</option>`
      );
    }
    if (!matchedAny) {
      opts.unshift(
        `<option value="__custom__" selected>${escapeHtml(acc.game_name || t("customGameOpt"))} (${escapeHtml(acc.place_id || "-")})</option>`
      );
    }
    return opts.join("");
  }

  function buildPolicyBadges(acc) {
    const badges = [];
    if (acc.group_tag) {
      badges.push(`<span class="group-pill">${escapeHtml(acc.group_tag)}</span>`);
    }
    if (acc.join_mode && acc.join_mode !== "auto") {
      badges.push(`<span class="policy-pill">${escapeHtml(acc.join_mode.toUpperCase())}</span>`);
    } else if (acc.private_server_override) {
      badges.push(`<span class="policy-pill">VIP</span>`);
    }
    if (
      acc.disconnect_grace_sec ||
      acc.teleport_grace_sec ||
      acc.relaunch_cooldown_sec ||
      acc.join_timeout_sec
    ) {
      badges.push(`<span class="policy-pill">Custom</span>`);
    }
    if (acc.periodic_restart_min > 0) {
      badges.push(`<span class="policy-pill">↻ ${acc.periodic_restart_min}m</span>`);
    }
    if (acc.max_retries > 0) {
      badges.push(`<span class="policy-pill">Max ${acc.max_retries}</span>`);
    }
    return badges.join("");
  }

  function renderAccountCard(acc, presets) {
    const isSel = state.selectedIds.has(acc.account_id);
    const tone = statusTone(acc.status);
    const statusText = statusLabel(acc.status);
    const isRunning = acc.pid !== null;
    const dotClass = tone === "ok" ? "green" : tone === "err" ? "red" : tone === "warn" ? "amber" : "";
    const titleName = acc.alias || acc.display_name || acc.username || acc.account_id;
    const initial = escapeHtml((titleName[0] || "R").toUpperCase());
    const avatarHtml = acc.avatar_url
      ? `<img class="card-avatar" src="${escapeHtml(acc.avatar_url)}" alt="${escapeHtml(titleName)}" loading="lazy" draggable="false" />`
      : `<div class="card-avatar-fallback" aria-hidden="true">${initial}</div>`;

    const pidText = isRunning
      ? `PID ${acc.pid}${acc.window_visible ? "" : " (Tray)"}`
      : state.lang === "en"
      ? "Not running"
      : "ยังไม่เปิด";

    const moveBtnLabel = acc.enabled ? t("moveToInactive") : t("moveToActive");
    const policyBadges = buildPolicyBadges(acc);

    return `
    <article class="account-card ${isSel ? "selected" : ""} ${acc.enabled ? "" : "disabled-card"}" draggable="true" data-id="${escapeHtml(acc.account_id)}">
      <div class="card-top">
        <div class="card-identity">
          <span class="drag-grip" aria-hidden="true" title="Drag">
            <svg width="12" height="14" viewBox="0 0 12 14" fill="currentColor">
              <circle cx="3" cy="2.5" r="1.2"/><circle cx="9" cy="2.5" r="1.2"/>
              <circle cx="3" cy="7" r="1.2"/><circle cx="9" cy="7" r="1.2"/>
              <circle cx="3" cy="11.5" r="1.2"/><circle cx="9" cy="11.5" r="1.2"/>
            </svg>
          </span>
          <input type="checkbox" class="checkbox-custom card-chk" data-action="select" data-id="${escapeHtml(acc.account_id)}" ${isSel ? "checked" : ""} aria-label="Select ${escapeHtml(titleName)}" />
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
          <button type="button" class="icon-btn ghost" data-action="launch" data-id="${escapeHtml(acc.account_id)}" title="Relaunch" aria-label="Relaunch ${escapeHtml(titleName)}">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/></svg>
          </button>
          <button type="button" class="icon-btn ghost" data-action="edit" data-id="${escapeHtml(acc.account_id)}" title="Edit" aria-label="Edit ${escapeHtml(titleName)}">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/></svg>
          </button>
        </div>
      </div>

      <div class="card-game-row">
        <select class="card-game-select" data-action="change-game" data-id="${escapeHtml(acc.account_id)}" aria-label="Game for ${escapeHtml(titleName)}">
          ${buildGameOptionsHtml(acc, presets)}
        </select>
        <span class="status-chip ${tone}">${escapeHtml(statusText)}</span>
      </div>

      ${policyBadges ? `<div class="card-badges-row">${policyBadges}</div>` : ""}

      <div class="card-watchdog-strip">
        <div class="strip-left" title="${escapeHtml(acc.last_event || "")}">
          <span class="pid-tag">${escapeHtml(pidText)}</span>
          <span class="strip-event">· ${escapeHtml(acc.last_event || "Ready")}</span>
        </div>
        <div class="strip-right">
          <button type="button" class="mini-toggle" data-action="toggle-enabled" data-id="${escapeHtml(acc.account_id)}" aria-pressed="${acc.enabled ? "true" : "false"}">
            <span class="mini-dot" aria-hidden="true"></span>
            <span>Auto-Rejoin</span>
          </button>
        </div>
      </div>

      <div class="card-footer">
        <span class="card-time">${escapeHtml(formatRelativeTime(acc.last_used_at))} · ${Number(acc.rejoin_count || 0)}x</span>
        <div class="card-footer-actions">
          ${
            acc.status === "AUTH_ERROR"
              ? `<button type="button" class="btn-refresh-ql" data-action="refresh-ql" data-id="${escapeHtml(acc.account_id)}">${escapeHtml(t("refreshQl"))}</button>`
              : ""
          }
          <button type="button" class="btn-move-lane" data-action="move-lane" data-id="${escapeHtml(acc.account_id)}" data-target-enabled="${acc.enabled ? "false" : "true"}">${escapeHtml(moveBtnLabel)}</button>
          ${
            isRunning
              ? `<button type="button" class="btn-card-stop" data-action="kill" data-id="${escapeHtml(acc.account_id)}">
                  <svg width="11" height="11" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="4" y="4" width="16" height="16" rx="2"/></svg>
                  <span>${escapeHtml(t("btnKill"))}</span>
                </button>`
              : `<button type="button" class="btn-card-launch" data-action="launch" data-id="${escapeHtml(acc.account_id)}">
                  <svg width="11" height="11" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><polygon points="6 4 20 12 6 20 6 4"/></svg>
                  <span>${escapeHtml(t("btnLaunch"))}</span>
                </button>`
          }
          <button type="button" class="icon-btn ghost danger" data-action="delete" data-id="${escapeHtml(acc.account_id)}" title="Delete" aria-label="Delete ${escapeHtml(titleName)}">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"/><path d="M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"/></svg>
          </button>
        </div>
      </div>
    </article>`;
  }

  function renderCards(s) {
    if (state.draggingId !== null) return;
    if (document.activeElement && document.activeElement.classList?.contains("card-game-select")) return;

    const accounts = s.accounts || [];
    const presets = s.config?.game_presets || [];
    const board = $("board-lanes");
    const inactiveBox = $("lane-inactive-cards");
    const activeBox = $("lane-active-cards");
    const emptyEl = $("empty-state");

    const validIds = new Set(accounts.map((a) => a.account_id));
    for (const sid of [...state.selectedIds]) {
      if (!validIds.has(sid)) state.selectedIds.delete(sid);
    }

    if (accounts.length === 0) {
      board.classList.add("hidden");
      emptyEl.classList.remove("hidden");
      const single = s.single || {};
      const chip = $("single-status-chip");
      chip.textContent = statusLabel(single.status || "STOPPED");
      chip.className = `status-chip ${statusTone(single.status || "STOPPED")}`;
      const pidTxt = (single.pids || []).length ? `PID ${(single.pids || []).join(", ")}` : "-";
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
      lang: state.lang,
      filter: state.filter,
      group: state.groupFilter,
      sort: state.sort,
      search: state.search,
      sel: [...state.selectedIds],
      presets: presets.map((p) => [p.preset_id, p.name, p.place_id]),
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
        a.game_preset_id,
        a.game_name,
        a.join_mode,
        a.disconnect_grace_sec,
        a.teleport_grace_sec,
        a.relaunch_cooldown_sec,
        a.join_timeout_sec,
        a.max_retries,
        a.periodic_restart_min,
        a.group_tag,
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
      ? inactiveAccounts.map((a) => renderAccountCard(a, presets)).join("")
      : `<div class="lane-empty-drop">${escapeHtml(t("laneInactiveSub"))}</div>`;

    activeBox.innerHTML = activeAccounts.length
      ? activeAccounts.map((a) => renderAccountCard(a, presets)).join("")
      : `<div class="lane-empty-drop">${escapeHtml(t("laneActiveSub"))}</div>`;

    updateSelectionUI(visibleAccounts);
  }

  function updateSelectionUI(visibleAccounts) {
    const count = state.selectedIds.size;
    const pill = $("selected-count-pill");
    pill.textContent = state.lang === "en" ? `${count} selected` : `${count} ที่เลือก`;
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

  function renderPresetList(s) {
    const presets = s.config?.game_presets || [];
    const defaultPid = s.config?.place_id || "";
    const box = $("preset-list");
    if (!box) return;
    box.innerHTML = presets
      .map((p) => {
        const isDef = p.place_id === defaultPid;
        const iconHtml = p.icon_url
          ? `<img class="preset-icon" src="${escapeHtml(p.icon_url)}" alt="" />`
          : `<div class="preset-icon" style="display:grid;place-items:center;font-weight:700;font-size:12px;color:var(--text-secondary)">${escapeHtml((p.name || "G")[0].toUpperCase())}</div>`;
        return `
        <div class="preset-item">
          <div class="preset-item-left">
            ${iconHtml}
            <div style="min-width:0">
              <div class="preset-item-name">${escapeHtml(p.name)} ${isDef ? '<span class="group-pill">Default</span>' : ""}</div>
              <div class="mono-muted">${escapeHtml(p.place_id)}</div>
            </div>
          </div>
          <div class="preset-item-actions">
            ${
              !isDef
                ? `<button type="button" class="btn-ghost-pill small-pill" data-preset-default="${escapeHtml(p.place_id)}">Default</button>`
                : ""
            }
            ${
              presets.length > 1
                ? `<button type="button" class="icon-btn ghost danger" data-preset-delete="${escapeHtml(p.preset_id)}" aria-label="Delete preset">
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M3 6h18"/><path d="M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"/></svg>
                  </button>`
                : ""
            }
          </div>
        </div>`;
      })
      .join("");
  }

  function hydrateMonitors(monitors, selectedIdx) {
    const sel = $("cfg-monitor");
    if (!sel || !Array.isArray(monitors)) return;
    sel.innerHTML = monitors
      .map((m) => `<option value="${m.index}" ${Number(m.index) === Number(selectedIdx) ? "selected" : ""}>${escapeHtml(m.label)}</option>`)
      .join("");
  }

  function hydrateSettingsForm(s) {
    const cfg = s.config;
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

    $("cfg-language").value = cfg.language || "th";
    $("cfg-layout-mode").value = cfg.window_layout_mode || "grid";
    $("cfg-win-w").value = cfg.window_width || 800;
    $("cfg-win-h").value = cfg.window_height || 600;
    $("custom-size-row").classList.toggle("hidden", $("cfg-layout-mode").value !== "custom_size");
    $("cfg-webhook-url").value = cfg.discord_webhook_url || "";
    hydrateMonitors(s.monitors || [], cfg.window_monitor || 0);
    renderPresetList(s);
    state.settingsHydrated = true;
  }

  function renderLogs(logs) {
    const sig = String((logs || []).length) + ":" + (logs && logs.length ? logs[logs.length - 1] : "");
    if (sig === state.lastLogsSig) return;
    state.lastLogsSig = sig;
    const term = $("log-terminal");
    term.textContent = (logs || []).length ? logs.join("\n") : "-";
    term.scrollTop = term.scrollHeight;
  }

  function applyState(s) {
    state.server = s;
    if (!state.appearanceDirty) {
      applyAppearance(s.config);
    }
    renderHeaderAndFooter(s);
    renderCards(s);
    renderLogs(s.logs || []);
    if (!state.settingsHydrated && s.config) {
      hydrateSettingsForm(s);
    } else if (!$("side-drawer").classList.contains("hidden")) {
      renderPresetList(s);
    }
    if (s.needs_setup && !state.wizardDismissed && $("modal-wizard").classList.contains("hidden")) {
      openWizard();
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
    state.appearanceDirty = false;
    $("drawer-backdrop").classList.remove("hidden");
    $("side-drawer").classList.remove("hidden");
    switchDrawerTab(tab);
    if (state.server) {
      applyAppearance(state.server.config);
      hydrateSettingsForm(state.server);
    }
  }

  function closeDrawer() {
    $("drawer-backdrop").classList.add("hidden");
    $("side-drawer").classList.add("hidden");
    if (state.appearanceDirty) {
      state.appearanceDirty = false;
      if (state.server?.config) applyAppearance(state.server.config);
    }
  }

  function switchDrawerTab(tab) {
    document.querySelectorAll("[data-drawer-tab]").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.drawerTab === tab);
    });
    $("form-settings").classList.toggle("hidden", tab !== "settings");
    $("panel-appearance").classList.toggle("hidden", tab !== "appearance");
    $("panel-alerts").classList.toggle("hidden", tab !== "alerts");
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

  // Account Modal + Quick Login + Policy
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

  function gatherAccountPolicyPayload() {
    const presetVal = $("acc-game-preset").value;
    return {
      alias: $("acc-alias").value.trim(),
      group_tag: $("acc-group-tag").value.trim(),
      game_preset_id: presetVal && presetVal !== "__custom__" ? presetVal : "",
      join_mode: $("acc-join-mode").value,
      place_id: $("acc-place-override").value.trim(),
      private_server_url: $("acc-ps-override").value.trim(),
      job_id: $("acc-job-id").value.trim(),
      disconnect_grace_sec: $("acc-disc-grace").value.trim() ? Number($("acc-disc-grace").value) : null,
      teleport_grace_sec: $("acc-tp-grace").value.trim() ? Number($("acc-tp-grace").value) : null,
      relaunch_cooldown_sec: $("acc-cooldown").value.trim() ? Number($("acc-cooldown").value) : null,
      join_timeout_sec: $("acc-join-timeout").value.trim() ? Number($("acc-join-timeout").value) : null,
      max_retries: Number($("acc-max-retries").value || 0),
      periodic_restart_min: Number($("acc-periodic-min").value || 0),
    };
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
            ...gatherAccountPolicyPayload(),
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
    $("acc-panel-policy").classList.toggle("hidden", tab !== "policy");
    $("btn-save-policy").classList.toggle("hidden", !state.editingAccountId);
    if (tab === "quick" && !state.qlSessionId) {
      startQuickLoginSession();
    } else if (tab !== "quick") {
      stopQuickLoginPolling(true);
    }
  }

  function hydrateAccountPresetSelect(selectedPresetId = "") {
    const presets = state.server?.config?.game_presets || [];
    const sel = $("acc-game-preset");
    const opts = [`<option value="">(ใช้เกมหลักเริ่มต้น)</option>`];
    for (const p of presets) {
      opts.push(
        `<option value="${escapeHtml(p.preset_id)}" ${p.preset_id === selectedPresetId ? "selected" : ""}>${escapeHtml(p.name)} (${escapeHtml(p.place_id)})</option>`
      );
    }
    sel.innerHTML = opts.join("");
  }

  function openAccountModal(account = null, defaultTab = null) {
    state.editingAccountId = account ? account.account_id : null;
    $("modal-account-title").textContent = account
      ? `${account.alias || account.username}`
      : t("addAccount");
    $("acc-alias").value = account ? account.alias || "" : "";
    $("acc-group-tag").value = account ? account.group_tag || "" : "";
    hydrateAccountPresetSelect(account ? account.game_preset_id || "" : "");
    $("acc-join-mode").value = account ? account.join_mode || "auto" : "auto";
    $("acc-place-override").value = account ? account.place_id_override || "" : "";
    $("acc-ps-override").value = account ? account.private_server_override || "" : "";
    $("acc-job-id").value = account ? account.job_id || "" : "";
    $("acc-disc-grace").value = account?.disconnect_grace_sec ?? "";
    $("acc-tp-grace").value = account?.teleport_grace_sec ?? "";
    $("acc-cooldown").value = account?.relaunch_cooldown_sec ?? "";
    $("acc-join-timeout").value = account?.join_timeout_sec ?? "";
    $("acc-max-retries").value = account?.max_retries ?? 0;
    $("acc-periodic-min").value = account?.periodic_restart_min ?? 0;

    $("acc-cookie-input").value = "";
    $("acc-cookie-input").type = "password";
    $("btn-toggle-cookie-vis").textContent = "แสดง";
    $("lbl-acc-cookie").textContent = account ? "Cookie ใหม่ (เว้นว่างหากไม่เปลี่ยน)" : ".ROBLOSECURITY Cookie";
    $("acc-enabled").checked = account ? Boolean(account.enabled) : true;
    $("acc-cookie-error").classList.add("hidden");
    $("acc-policy-error").classList.add("hidden");

    $("modal-account-backdrop").classList.remove("hidden");
    $("modal-account").classList.remove("hidden");
    switchAccountModalTab(defaultTab || (account ? "policy" : "quick"));
  }

  function closeAccountModal(cancelQl = true) {
    stopQuickLoginPolling(cancelQl);
    $("modal-account-backdrop").classList.add("hidden");
    $("modal-account").classList.add("hidden");
    state.editingAccountId = null;
  }

  // First-Run Setup Wizard
  function renderWizardStep() {
    const step = state.wizardStep;
    $("wizard-title").textContent =
      state.lang === "en" ? `Rainblox Initial Setup (${step}/3)` : `ตั้งค่าเริ่มต้น Rainblox (${step}/3)`;
    for (let i = 1; i <= 3; i += 1) {
      $(`wiz-step-${i}`).classList.toggle("hidden", i !== step);
      document.querySelector(`[data-wiz-dot="${i}"]`)?.classList.toggle("active", i === step);
    }
    $("btn-wiz-prev").classList.toggle("hidden", step === 1);
    $("btn-wiz-next").classList.toggle("hidden", step === 3);
    $("btn-wiz-finish").classList.toggle("hidden", step !== 3);
    $("btn-wiz-finish-add").classList.toggle("hidden", step !== 3);
    if (step === 3 && state.server) {
      $("wiz-lock-info").textContent = `Multi-Instance: ${state.server.multi_lock_status} — ${state.server.multi_lock_detail}`;
    }
  }

  function openWizard() {
    const cfg = state.server?.config || {};
    state.appearanceDirty = false;
    state.wizardStep = 1;
    $("wiz-language").value = cfg.language || state.lang || "th";
    $("wiz-game-input").value = cfg.place_id || "8304191830";
    $("wiz-ps-url").value = cfg.private_server_url || "";
    $("wiz-multi-instance").checked = cfg.enable_multi_instance !== false;
    state.wizardGame = {
      place_id: cfg.place_id || "8304191830",
      name: cfg.game_name || "Anime Adventures",
      universe_id: cfg.universe_id || "",
      icon_url: "",
    };
    $("wiz-preview-name").textContent = state.wizardGame.name;
    $("wiz-preview-pid").textContent = `PlaceId: ${state.wizardGame.place_id}`;
    $("wiz-preview-img").classList.add("hidden");

    document.querySelectorAll("[data-wiz-density]").forEach((b) => {
      b.classList.toggle("active", b.dataset.wizDensity === (cfg.view_density || state.density));
    });
    document.querySelectorAll("[data-wiz-theme]").forEach((b) => {
      b.classList.toggle("active", b.dataset.wizTheme === (cfg.accent_theme || state.theme));
    });

    renderWizardStep();
    $("modal-wizard-backdrop").classList.remove("hidden");
    $("modal-wizard").classList.remove("hidden");
  }

  function closeWizard() {
    state.wizardDismissed = true;
    $("modal-wizard-backdrop").classList.add("hidden");
    $("modal-wizard").classList.add("hidden");
    if (state.appearanceDirty) {
      state.appearanceDirty = false;
      if (state.server?.config) applyAppearance(state.server.config);
    }
  }

  async function finishWizard(openQuickAdd = false) {
    try {
      const res = await api("/api/wizard/complete", {
        method: "POST",
        body: {
          language: $("wiz-language").value,
          view_density: state.density,
          accent_theme: state.theme,
          place_id: state.wizardGame.place_id,
          game_name: state.wizardGame.name,
          universe_id: state.wizardGame.universe_id,
          icon_url: state.wizardGame.icon_url,
          private_server_url: $("wiz-ps-url").value.trim(),
          enable_multi_instance: $("wiz-multi-instance").checked,
        },
      });
      if (res.state) {
        state.appearanceDirty = false;
        state.settingsHydrated = false;
        applyState(res.state);
      } else {
        state.appearanceDirty = false;
      }
      closeWizard();
      showToast("บันทึกการตั้งค่าเริ่มต้นแล้ว", "ok");
      if (openQuickAdd) openAccountModal(null, "quick");
    } catch (err) {
      showToast(err.message, "err");
    }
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
    $("btn-empty-wizard").addEventListener("click", openWizard);

    $("btn-single-rejoin").addEventListener("click", async () => {
      try {
        await api("/api/watchdog/rejoin-all", { method: "POST", body: {} });
        showToast("ส่งคำสั่งรีจอยน์เดี่ยวแล้ว", "ok");
        setTimeout(fetchState, 600);
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    // Search & filter & sort & group filter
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

    $("select-group-filter").addEventListener("change", (e) => {
      state.groupFilter = e.target.value;
      if (state.server) renderCards(state.server);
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

    // Quick per-card game switcher (change event on select)
    boardEl.addEventListener("change", async (e) => {
      const sel = e.target.closest('[data-action="change-game"]');
      if (!sel) return;
      const accId = sel.dataset.id;
      const val = sel.value;
      if (!accId || val === "__custom__") return;
      try {
        const res = await api(`/api/accounts/${encodeURIComponent(accId)}`, {
          method: "PUT",
          body: { game_preset_id: val },
        });
        if (res.state) applyState(res.state);
        showToast("เปลี่ยนเกมเป้าหมายของบัญชีแล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    // Card delegated click actions
    boardEl.addEventListener("click", async (e) => {
      const target = e.target.closest("[data-action]");
      if (!target) return;
      const action = target.dataset.action;
      if (action === "change-game") return;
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
        openAccountModal(acc, "policy");
        return;
      }

      if (action === "refresh-ql") {
        openAccountModal(acc, "quick");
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
    $("btn-open-appearance").addEventListener("click", () => openDrawer("appearance"));
    $("btn-open-logs").addEventListener("click", () => openDrawer("logs"));
    $("btn-close-drawer").addEventListener("click", closeDrawer);
    $("drawer-backdrop").addEventListener("click", closeDrawer);
    document.querySelectorAll("[data-drawer-tab]").forEach((btn) => {
      btn.addEventListener("click", () => switchDrawerTab(btn.dataset.drawerTab));
    });

    // Game Presets lookup / add / default / delete
    $("btn-preset-lookup").addEventListener("click", async () => {
      const raw = $("preset-lookup-input").value.trim();
      if (!raw) return;
      $("btn-preset-lookup").disabled = true;
      try {
        const res = await api("/api/games/lookup", { method: "POST", body: { input: raw } });
        state.lookedUpGame = res.game;
        $("preset-preview").classList.remove("hidden");
        $("preset-preview-name").textContent = res.game.name;
        $("preset-preview-pid").textContent = `PlaceId: ${res.game.place_id}`;
        const img = $("preset-preview-img");
        if (res.game.icon_url) {
          img.src = res.game.icon_url;
          img.classList.remove("hidden");
        } else {
          img.classList.add("hidden");
        }
      } catch (err) {
        showToast(err.message, "err");
      } finally {
        $("btn-preset-lookup").disabled = false;
      }
    });

    $("btn-preset-add").addEventListener("click", async () => {
      if (!state.lookedUpGame) return;
      try {
        const res = await api("/api/games/presets", {
          method: "POST",
          body: {
            name: state.lookedUpGame.name,
            place_id: state.lookedUpGame.place_id,
            universe_id: state.lookedUpGame.universe_id || "",
            icon_url: state.lookedUpGame.icon_url || "",
            private_server_url: state.lookedUpGame.private_server_url || "",
          },
        });
        $("preset-preview").classList.add("hidden");
        $("preset-lookup-input").value = "";
        state.lookedUpGame = null;
        if (res.state) {
          applyState(res.state);
          renderPresetList(res.state);
        }
        showToast("เพิ่มเกมเข้าคลังแล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("preset-list").addEventListener("click", async (e) => {
      const defBtn = e.target.closest("[data-preset-default]");
      if (defBtn) {
        const pid = defBtn.dataset.presetDefault;
        const p = (state.server?.config?.game_presets || []).find((x) => x.place_id === pid);
        if (!p) return;
        try {
          const res = await api("/api/games/presets", { method: "POST", body: { ...p, set_default: true } });
          if (res.state) {
            state.settingsHydrated = false;
            applyState(res.state);
          }
          showToast(`ตั้ง ${p.name} เป็นเกมหลักแล้ว`, "ok");
        } catch (err) {
          showToast(err.message, "err");
        }
        return;
      }

      const delBtn = e.target.closest("[data-preset-delete]");
      if (delBtn) {
        const pidId = delBtn.dataset.presetDelete;
        try {
          const res = await api(`/api/games/presets/${encodeURIComponent(pidId)}`, { method: "DELETE" });
          if (res.state) {
            applyState(res.state);
            renderPresetList(res.state);
          }
          showToast("ลบเกมออกจากคลังแล้ว", "ok");
        } catch (err) {
          showToast(err.message, "err");
        }
      }
    });

    // Save global settings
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

    // Personalization & Window Layout
    $("cfg-language").addEventListener("change", (e) => {
      state.appearanceDirty = true;
      applyLanguage(e.target.value);
    });

    document.querySelectorAll("[data-density-opt]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.appearanceDirty = true;
        applyAppearance({ accent_theme: state.theme, view_density: btn.dataset.densityOpt, language: state.lang });
      });
    });

    document.querySelectorAll("[data-theme-opt]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.appearanceDirty = true;
        applyAppearance({ accent_theme: btn.dataset.themeOpt, view_density: state.density, language: state.lang });
      });
    });

    $("cfg-layout-mode").addEventListener("change", (e) => {
      $("custom-size-row").classList.toggle("hidden", e.target.value !== "custom_size");
    });

    async function saveAppearanceAndLayout() {
      try {
        const res = await api("/api/settings", {
          method: "POST",
          body: {
            language: $("cfg-language").value,
            view_density: state.density,
            accent_theme: state.theme,
            window_monitor: Number($("cfg-monitor").value || 0),
            window_layout_mode: $("cfg-layout-mode").value,
            window_width: Number($("cfg-win-w").value || 800),
            window_height: Number($("cfg-win-h").value || 600),
          },
        });
        if (res.state) {
          state.appearanceDirty = false;
          applyState(res.state);
        } else {
          state.appearanceDirty = false;
        }
        showToast("บันทึกการปรับแต่งและตำแหน่งจอแล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    }

    $("btn-save-appearance").addEventListener("click", saveAppearanceAndLayout);
    $("btn-tile-now-drawer").addEventListener("click", async () => {
      await saveAppearanceAndLayout();
      const res = await api("/api/tile-windows", { method: "POST", body: {} });
      showToast(`จัดเรียงหน้าต่าง ${res.tiled || 0} จอแล้ว`, "ok");
    });

    $("btn-reopen-wizard").addEventListener("click", () => {
      closeDrawer();
      openWizard();
    });

    $("btn-export-cfg").addEventListener("click", async () => {
      try {
        const data = await api("/api/config/export");
        const blob = new Blob([JSON.stringify(data, null, 2)], { type: "application/json" });
        const a = document.createElement("a");
        a.href = URL.createObjectURL(blob);
        a.download = "rainblox_config_backup.json";
        a.click();
        URL.revokeObjectURL(a.href);
        showToast("Export การตั้งค่าแล้ว (ไม่รวม Cookie)", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-import-cfg").addEventListener("click", () => $("input-import-file").click());
    $("input-import-file").addEventListener("change", async (e) => {
      const file = e.target.files?.[0];
      e.target.value = "";
      if (!file) return;
      try {
        const parsed = JSON.parse(await file.text());
        const res = await api("/api/config/import", { method: "POST", body: parsed });
        state.settingsHydrated = false;
        if (res.state) applyState(res.state);
        showToast("Import การตั้งค่าสำเร็จ", "ok");
      } catch (err) {
        showToast(`Import ไม่สำเร็จ: ${err.message}`, "err");
      }
    });

    // Discord Webhook
    $("btn-save-webhook").addEventListener("click", async () => {
      try {
        const res = await api("/api/settings", {
          method: "POST",
          body: { discord_webhook_url: $("cfg-webhook-url").value.trim() },
        });
        if (res.state) applyState(res.state);
        showToast("บันทึก Discord Webhook แล้ว", "ok");
      } catch (err) {
        showToast(err.message, "err");
      }
    });

    $("btn-test-webhook").addEventListener("click", async () => {
      try {
        await api("/api/webhook/test", {
          method: "POST",
          body: { webhook_url: $("cfg-webhook-url").value.trim() },
        });
        showToast("ส่งข้อความทดสอบไป Discord แล้ว", "ok");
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

    $("btn-copy-logs").addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText($("log-terminal").textContent || "");
        showToast("คัดลอกบันทึกแล้ว", "ok");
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
    $("btn-policy-back").addEventListener("click", () => {
      if (state.editingAccountId) closeAccountModal(true);
      else switchAccountModalTab("quick");
    });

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
          ...gatherAccountPolicyPayload(),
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

    $("btn-save-policy").addEventListener("click", async () => {
      if (!state.editingAccountId) return;
      const errBox = $("acc-policy-error");
      errBox.classList.add("hidden");
      try {
        const res = await api(`/api/accounts/${encodeURIComponent(state.editingAccountId)}`, {
          method: "PUT",
          body: gatherAccountPolicyPayload(),
        });
        if (res.state) applyState(res.state);
        showToast("บันทึกตั้งค่าเกมและ Auto-Rejoin ของบัญชีแล้ว", "ok");
        closeAccountModal(true);
      } catch (err) {
        errBox.textContent = err.message;
        errBox.classList.remove("hidden");
      }
    });

    // Setup Wizard events
    $("btn-close-wizard").addEventListener("click", closeWizard);
    $("modal-wizard-backdrop").addEventListener("click", closeWizard);
    $("wiz-language").addEventListener("change", (e) => {
      state.appearanceDirty = true;
      applyLanguage(e.target.value);
    });
    document.querySelectorAll("[data-wiz-density]").forEach((b) => {
      b.addEventListener("click", () => {
        state.appearanceDirty = true;
        applyAppearance({ accent_theme: state.theme, view_density: b.dataset.wizDensity, language: state.lang });
        document.querySelectorAll("[data-wiz-density]").forEach((x) => x.classList.toggle("active", x === b));
      });
    });
    document.querySelectorAll("[data-wiz-theme]").forEach((b) => {
      b.addEventListener("click", () => {
        state.appearanceDirty = true;
        applyAppearance({ accent_theme: b.dataset.wizTheme, view_density: state.density, language: state.lang });
        document.querySelectorAll("[data-wiz-theme]").forEach((x) => x.classList.toggle("active", x === b));
      });
    });
    $("btn-wiz-lookup").addEventListener("click", async () => {
      const raw = $("wiz-game-input").value.trim();
      if (!raw) return;
      $("btn-wiz-lookup").disabled = true;
      try {
        const res = await api("/api/games/lookup", { method: "POST", body: { input: raw } });
        state.wizardGame = res.game;
        $("wiz-preview-name").textContent = res.game.name;
        $("wiz-preview-pid").textContent = `PlaceId: ${res.game.place_id}`;
        if (res.game.private_server_url) $("wiz-ps-url").value = res.game.private_server_url;
        const img = $("wiz-preview-img");
        if (res.game.icon_url) {
          img.src = res.game.icon_url;
          img.classList.remove("hidden");
        } else {
          img.classList.add("hidden");
        }
      } catch (err) {
        showToast(err.message, "err");
      } finally {
        $("btn-wiz-lookup").disabled = false;
      }
    });
    $("btn-wiz-prev").addEventListener("click", () => {
      state.wizardStep = Math.max(1, state.wizardStep - 1);
      renderWizardStep();
    });
    $("btn-wiz-next").addEventListener("click", () => {
      state.wizardStep = Math.min(3, state.wizardStep + 1);
      renderWizardStep();
    });
    $("btn-wiz-finish").addEventListener("click", () => finishWizard(false));
    $("btn-wiz-finish-add").addEventListener("click", () => finishWizard(true));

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
        else if (!$("modal-wizard").classList.contains("hidden")) closeWizard();
        else if (!$("modal-account").classList.contains("hidden")) closeAccountModal(true);
        else if (!$("side-drawer").classList.contains("hidden")) closeDrawer();
      }
    });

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
