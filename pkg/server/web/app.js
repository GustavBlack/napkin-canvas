(() => {
  "use strict";

  // =========================================================================
  // Constants & Theme/Agent Palette (exact parity with canvas-model/presence.rs)
  // =========================================================================

  const AGENT_PALETTE = [
    "#3b82f6",
    "#ef4444",
    "#10b981",
    "#f59e0b",
    "#8b5cf6",
    "#ec4899",
    "#06b6d4",
    "#84cc16",
    "#f97316",
    "#6366f1",
    "#14b8a6",
    "#d946ef",
  ];

  const INK_COLORS = {
    dark: {
      ink: "#eeece6",
      red: "#e5484d",
      blue: "#3b82f6",
      green: "#2f9e5f",
      yellow: "#f2c200",
    },
    light: {
      ink: "#17150f",
      red: "#e5484d",
      blue: "#3b82f6",
      green: "#2f9e5f",
      yellow: "#f2c200",
    },
  };

  const STATUS_LABELS = {
    idle: "idle",
    inspecting: "inspecting",
    editing: "editing",
    rendering: "rendering",
    waiting_for_tag: "waiting",
  };

  const STORAGE_THEME = "napkin_canvas_theme";
  const STORAGE_AGENT = "napkin_canvas_agent_name";
  const STORAGE_UNSAVED = "napkin_canvas_unsaved_";
  // Requests that only read, or that change nothing on disk: a failure here is not a lost save.
  const READ_OPS = new Set([
    "board.get",
    "artboard.inspect",
    "artboard.tree",
    "projects.list",
    "selection.set",
    "selection.get",
  ]);
  const SAVE_RETRY_MS = 15000;
  const RENDER_RETRY_MS = 5000;
  const MIN_ZOOM = 0.08;
  const MAX_ZOOM = 4.0;
  const SVG_NS = "http://www.w3.org/2000/svg";

  // =========================================================================
  // Application State
  // =========================================================================

  const state = {
    auth: {
      authRequired: false,
      authenticated: true,
      defaultProject: "default",
      publicUrl: null,
    },
    agentName: "",
    theme: "dark",
    project: "default",
    projects: [],
    cards: [],
    edges: [],
    areas: [],
    agents: [],
    claims: [],
    selection: { cardIds: [], activeArtboardId: null, element: null },
    selectedIds: new Set(),
    tool: "select", // "select" | "hand" | "note"
    spaceDown: false,
    camera: { x: 64, y: 64, z: 0.45 },
    cameraAnim: null,
    hasFittedProject: false,
    edit: {
      cardId: null,
      inspect: null,
      hoverEl: null,
      selectedEl: null,
      overflowOpen: false,
      netFailOpen: false,
      busy: false,
    },
    modal: null, // { type: "project" | "slide" | "text", ... }
    sse: null,
    sseReconnectTimer: null,
    zoomBucketTimer: null,
    hoverRaf: 0,
    pendingHoverPoint: null,
    toastTimer: null,
    toastCardId: null,
    activePointers: new Map(),
    gesture: null,
    lastTap: { time: 0, x: 0, y: 0, cardId: null },
    deleteUndoStack: [],
    deletingIds: new Set(),
    cardDom: new Map(),
    cursorDom: new Map(),
    // Save health. `unsaved` holds card positions that are on screen but not on disk.
    sseStatus: "reconnecting",
    unsaved: new Map(), // cardId -> { id, patch, at }
    saveError: null, // why the last save failed: { message, path, hint }
    loadError: null, // why the board could not be loaded
    retryingSaves: false,
    saveRetryTimer: null,
  };

  // =========================================================================
  // DOM References
  // =========================================================================

  const dom = {
    authScreen: document.getElementById("auth-screen"),
    authForm: document.getElementById("auth-form"),
    authToken: document.getElementById("auth-token"),
    authName: document.getElementById("auth-name"),
    authError: document.getElementById("auth-error"),
    authSubmit: document.getElementById("auth-submit"),

    app: document.getElementById("app"),
    viewport: document.getElementById("viewport"),
    stage: document.getElementById("stage"),
    layerAreas: document.getElementById("layer-areas"),
    layerEdges: document.getElementById("layer-edges"),
    edgesGroup: document.getElementById("edges-group"),
    pinLeaderGroup: document.getElementById("pin-leader-group"),
    layerCards: document.getElementById("layer-cards"),
    layerEdit: document.getElementById("layer-edit"),
    layerCursors: document.getElementById("layer-cursors"),

    projectSelect: document.getElementById("project-select"),
    btnNewProject: document.getElementById("btn-new-project"),
    artboardCount: document.getElementById("artboard-count"),
    modePill: document.getElementById("mode-pill"),
    connStatus: document.getElementById("conn-status"),
    connLabel: document.querySelector("#conn-status .conn-label"),

    agentAvatars: document.getElementById("agent-avatars"),
    liveCountPill: document.getElementById("live-count-pill"),
    liveCountText: document.getElementById("live-count-text"),
    presenceSep: document.getElementById("presence-sep"),
    btnNewSlide: document.getElementById("btn-new-slide"),
    btnPdf: document.getElementById("btn-pdf"),
    btnTheme: document.getElementById("btn-theme"),
    iconSun: document.getElementById("icon-sun"),
    iconMoon: document.getElementById("icon-moon"),
    btnSignout: document.getElementById("btn-signout"),

    toast: document.getElementById("toast"),
    toastDot: document.getElementById("toast-dot"),
    toastAgent: document.getElementById("toast-agent"),
    toastText: document.getElementById("toast-text"),
    saveBanner: document.getElementById("save-banner"),
    saveBannerTitle: document.getElementById("save-banner-title"),
    saveBannerDetail: document.getElementById("save-banner-detail"),
    saveBannerRetry: document.getElementById("save-banner-retry"),
    saveBannerCopy: document.getElementById("save-banner-copy"),
    saveBannerDiscard: document.getElementById("save-banner-discard"),

    toolButtons: Array.from(document.querySelectorAll(".tool-btn")),
    btnZoomOut: document.getElementById("btn-zoom-out"),
    btnZoomReset: document.getElementById("btn-zoom-reset"),
    btnZoomIn: document.getElementById("btn-zoom-in"),
    btnZoomFit: document.getElementById("btn-zoom-fit"),

    inspector: document.getElementById("inspector"),
    inspCardCode: document.getElementById("insp-card-code"),
    inspCardTitle: document.getElementById("insp-card-title"),
    btnInspClose: document.getElementById("btn-insp-close"),
    inspDiagnostics: document.getElementById("insp-diagnostics"),
    btnDiagOverflows: document.getElementById("btn-diag-overflows"),
    btnDiagNet: document.getElementById("btn-diag-net"),
    diagOverflowsList: document.getElementById("diag-overflows-list"),
    diagNetList: document.getElementById("diag-net-list"),
    inspEmpty: document.getElementById("insp-empty"),
    btnInspDuplicateEmpty: document.getElementById("btn-insp-duplicate-empty"),
    inspBody: document.getElementById("insp-body"),
    inspTag: document.getElementById("insp-tag"),
    inspLabel: document.getElementById("insp-label"),
    inspSelector: document.getElementById("insp-selector"),
    inspSource: document.getElementById("insp-source"),
    inspX: document.getElementById("insp-x"),
    inspY: document.getElementById("insp-y"),
    inspW: document.getElementById("insp-w"),
    inspH: document.getElementById("insp-h"),
    inspFontSize: document.getElementById("insp-font-size"),
    inspColorSwatch: document.getElementById("insp-color-swatch"),
    inspColor: document.getElementById("insp-color"),
    inspBgSwatch: document.getElementById("insp-bg-swatch"),
    inspBg: document.getElementById("insp-bg"),
    inspPadding: document.getElementById("insp-padding"),
    btnInspEditText: document.getElementById("btn-insp-edit-text"),
    btnInspFontDec: document.getElementById("btn-insp-font-dec"),
    btnInspFontInc: document.getElementById("btn-insp-font-inc"),
    btnInspHide: document.getElementById("btn-insp-hide"),
    btnInspDuplicate: document.getElementById("btn-insp-duplicate"),
    btnInspPin: document.getElementById("btn-insp-pin"),

    modalBackdrop: document.getElementById("modal-backdrop"),
    modalProject: document.getElementById("modal-project"),
    formProject: document.getElementById("form-project"),
    inputProjectName: document.getElementById("input-project-name"),
    errorProject: document.getElementById("error-project"),

    modalSlide: document.getElementById("modal-slide"),
    formSlide: document.getElementById("form-slide"),
    inputSlideTitle: document.getElementById("input-slide-title"),
    inputSlideViewport: document.getElementById("input-slide-viewport"),
    inputSlidePath: document.getElementById("input-slide-path"),
    errorSlide: document.getElementById("error-slide"),

    modalPdf: document.getElementById("modal-pdf"),
    formPdf: document.getElementById("form-pdf"),
    pdfScopeField: document.getElementById("pdf-scope-field"),
    inputPdfScope: document.getElementById("input-pdf-scope"),
    pdfExportStatus: document.getElementById("pdf-export-status"),
    errorPdf: document.getElementById("error-pdf"),
    btnPdfSubmit: document.getElementById("btn-pdf-submit"),

    modalText: document.getElementById("modal-text"),
    modalTextTitle: document.getElementById("modal-text-title"),
    modalTextContext: document.getElementById("modal-text-context"),
    modalTextLabel: document.getElementById("modal-text-label"),
    modalTextHint: document.getElementById("modal-text-hint"),
    formText: document.getElementById("form-text"),
    inputTextValue: document.getElementById("input-text-value"),
    errorText: document.getElementById("error-text"),
    btnTextSubmit: document.getElementById("btn-text-submit"),
  };

  // =========================================================================
  // Utilities
  // =========================================================================

  function clamp(v, min, max) {
    return Math.min(max, Math.max(min, v));
  }

  function sanitizeAgentName(raw) {
    if (!raw || typeof raw !== "string") return "";
    // Plain ASCII safe for HTTP X-Canvas-Agent header & server sanitize_agent_name
    const cleaned = raw
      .replace(/[^A-Za-z0-9 ._-]/g, "")
      .trim()
      .slice(0, 24)
      .trimEnd();
    return cleaned;
  }

  function agentColor(name) {
    const str = String(name || "").trim().toLowerCase();
    const bytes = new TextEncoder().encode(str);
    let hash = 0x811c9dc5;
    for (let i = 0; i < bytes.length; i += 1) {
      hash ^= bytes[i];
      hash = Math.imul(hash, 0x01000193) >>> 0;
    }
    return AGENT_PALETTE[hash % AGENT_PALETTE.length];
  }

  function agentColorOf(name) {
    const lower = String(name || "").toLowerCase();
    const found = state.agents.find((a) => a.name && a.name.toLowerCase() === lower);
    if (found && found.color && /^#[0-9a-fA-F]{3,8}$/.test(found.color)) {
      return found.color;
    }
    return agentColor(name);
  }

  function safeCssColor(val) {
    if (!val || typeof val !== "string") return null;
    const trimmed = val.trim();
    if (!trimmed || trimmed === "transparent" || trimmed === "rgba(0, 0, 0, 0)") {
      return null;
    }
    if (
      /^#[0-9a-fA-F]{3,8}$/.test(trimmed) ||
      /^(rgb|rgba|hsl|hsla|oklch|lab|lch)\([^;{}<>]+\)$/i.test(trimmed) ||
      /^[a-zA-Z]{3,24}$/.test(trimmed)
    ) {
      return trimmed;
    }
    return null;
  }

  function inkColorValue(colorKey) {
    const palette = INK_COLORS[state.theme] || INK_COLORS.dark;
    const key = String(colorKey || "ink").toLowerCase();
    return palette[key] || palette.ink;
  }

  function basename(pathStr) {
    if (!pathStr) return "";
    const parts = String(pathStr).split(/[\\/]/);
    return parts[parts.length - 1] || String(pathStr);
  }

  function fileStem(pathStr) {
    const base = basename(pathStr);
    const dot = base.lastIndexOf(".");
    return dot > 0 ? base.slice(0, dot) : base;
  }

  function cardLabel(card) {
    if (card.title && card.title.trim()) return card.title.trim();
    if (card.htmlPath) return fileStem(card.htmlPath);
    if (card.image) return fileStem(card.image);
    if (card.code) return card.code;
    return card.kind;
  }

  function resolveImageUrl(card, project) {
    const raw = card.image || card.mediaFile || card.url || card.src || "";
    if (!raw) return "";
    if (raw.startsWith("data:") || raw.startsWith("blob:") || raw.startsWith("/media/")) {
      return raw;
    }
    if (/^https?:\/\//i.test(raw)) {
      return raw;
    }
    // A file of the board: it can be anywhere in its folder, and have any name.
    return `/render/${encodeURIComponent(project)}/${encodeURIComponent(card.id)}?file=${encodeURIComponent(basename(raw))}`;
  }

  function getCard(id) {
    return state.cards.find((c) => c.id === id) || null;
  }

  function getClaimForCard(cardId) {
    const now = Date.now();
    return (
      state.claims.find(
        (cl) => cl.targetId === cardId && (!cl.expiresAtMs || cl.expiresAtMs > now)
      ) || null
    );
  }

  function isEditableTarget(target) {
    if (!target) return false;
    const el = target.nodeType === 1 ? target : target.parentElement;
    if (!el) return false;
    const tag = el.tagName;
    return (
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      Boolean(el.isContentEditable) ||
      Boolean(el.closest && el.closest('[contenteditable=""], [contenteditable="true"]'))
    );
  }

  function matchesShortcutKey(e, letter, code) {
    if (typeof e.key === "string" && /^[a-z]$/i.test(e.key)) {
      return e.key.toLowerCase() === letter;
    }
    return e.code === code;
  }

  function focusViewport() {
    if (dom.authScreen && !dom.authScreen.classList.contains("is-hidden")) return;
    const active = document.activeElement;
    if (
      active &&
      active !== dom.viewport &&
      active !== document.body &&
      typeof active.blur === "function"
    ) {
      active.blur();
    }
    if (typeof window.focus === "function") {
      window.focus();
    }
    if (document.activeElement !== dom.viewport) {
      dom.viewport.focus({ preventScroll: true });
    }
  }

  function screenToWorld(clientX, clientY) {
    const rect = dom.viewport.getBoundingClientRect();
    const sx = clientX - rect.left;
    const sy = clientY - rect.top;
    return {
      x: (sx - state.camera.x) / state.camera.z,
      y: (sy - state.camera.y) / state.camera.z,
    };
  }

  function currentScaleBucket() {
    const eff = state.camera.z * (window.devicePixelRatio || 1);
    if (eff < 0.7) return 0.5;
    if (eff < 1.4) return 1;
    return 2;
  }

  function artboardRenderUrl(card, bucket) {
    const rev = card.revision || "0";
    return `/render/${encodeURIComponent(state.project)}/${encodeURIComponent(card.id)}?rev=${encodeURIComponent(rev)}&scale=${bucket}`;
  }

  function formatElShort(el) {
    if (!el) return "";
    if (el.idAttr) return `${el.tag}#${el.idAttr}`;
    if (el.classes && el.classes.length > 0) return `${el.tag}.${el.classes[0]}`;
    return el.tag || "el";
  }

  function buildElementPin(card, inspectData, el) {
    const pin = {
      artboardId: card.id,
      file: (inspectData && inspectData.file) || card.htmlPath || "",
      selector: el.selector,
      tag: el.tag,
      line: el.line || 0,
      byteSpan: el.byteSpan || { start: 0, end: 0 },
      rect: el.rect,
    };
    if (el.textSpan) {
      pin.textSpan = el.textSpan;
    }
    return pin;
  }

  function renderMentionText(container, text) {
    container.textContent = "";
    const str = String(text || "");
    const re = /(^|[\s(])(@[A-Za-z0-9._-]+)/g;
    let lastIndex = 0;
    let match;
    while ((match = re.exec(str)) !== null) {
      const lead = match[1];
      const mention = match[2];
      const start = match.index + lead.length;
      if (start > lastIndex) {
        container.appendChild(document.createTextNode(str.slice(lastIndex, start)));
      }
      const chip = document.createElement("span");
      chip.className = "mention-chip";
      chip.style.setProperty("--mention-color", agentColorOf(mention.slice(1)));
      chip.textContent = mention;
      container.appendChild(chip);
      lastIndex = start + mention.length;
    }
    if (lastIndex < str.length) {
      container.appendChild(document.createTextNode(str.slice(lastIndex)));
    }
  }

  // =========================================================================
  // Theme & Toast
  // =========================================================================

  function applyTheme(mode) {
    state.theme = mode === "light" ? "light" : "dark";
    document.documentElement.setAttribute("data-theme", state.theme);
    try {
      localStorage.setItem(STORAGE_THEME, state.theme);
    } catch (_) {
      // ignore storage errors
    }
    dom.iconSun.classList.toggle("is-hidden", state.theme !== "dark");
    dom.iconMoon.classList.toggle("is-hidden", state.theme === "dark");
    // Re-render ink/shape cards whose default Ink swatch flips with theme
    if (state.cards.some((c) => c.kind === "shape" || c.kind === "ink")) {
      renderBoard();
    }
  }

  function showToast(text, opts = {}) {
    if (!text) return;
    if (state.toastTimer) {
      clearTimeout(state.toastTimer);
      state.toastTimer = null;
    }
    state.toastCardId = opts.cardId || null;
    dom.toastDot.style.backgroundColor = opts.color || "var(--accent)";
    if (opts.agent) {
      dom.toastAgent.textContent = opts.agent;
      dom.toastAgent.classList.remove("is-hidden");
    } else {
      dom.toastAgent.textContent = "";
      dom.toastAgent.classList.add("is-hidden");
    }
    dom.toastText.textContent = text;
    dom.toast.classList.remove("is-hidden");
    const duration = opts.duration || (opts.agent ? 9000 : 4200);
    state.toastTimer = setTimeout(hideToast, duration);
  }

  function hideToast() {
    if (state.toastTimer) {
      clearTimeout(state.toastTimer);
      state.toastTimer = null;
    }
    state.toastCardId = null;
    dom.toast.classList.add("is-hidden");
  }

  function setConnStatus(status) {
    state.sseStatus = status;
    renderConnStatus();
  }

  // The pill says "live" only when the event stream is up AND nothing is waiting to be saved:
  // a healthy connection must not hide a save that failed.
  function renderConnStatus() {
    const status = state.sseStatus;
    dom.connStatus.classList.remove("is-reconnecting", "is-offline", "is-unsaved");
    if (state.loadError) {
      dom.connStatus.classList.add("is-offline");
      dom.connLabel.textContent = "board not loaded";
    } else if (state.unsaved.size > 0 || state.saveError) {
      dom.connStatus.classList.add("is-unsaved");
      dom.connLabel.textContent = "not saved";
    } else if (status === "live") {
      dom.connLabel.textContent = "live";
    } else if (status === "reconnecting") {
      dom.connStatus.classList.add("is-reconnecting");
      dom.connLabel.textContent = "reconnecting...";
    } else {
      dom.connStatus.classList.add("is-offline");
      dom.connLabel.textContent = "offline";
    }
  }

  // =========================================================================
  // API Client
  // =========================================================================

  class ApiError extends Error {
    constructor(message, status, body) {
      super(message);
      this.status = status;
      this.body = body;
    }
  }

  function buildHeaders(extra) {
    const headers = Object.assign({}, extra || {});
    const safeAgent = sanitizeAgentName(state.agentName);
    if (safeAgent) {
      headers["X-Canvas-Agent"] = safeAgent;
    }
    return headers;
  }

  async function parseResponse(res) {
    let data = null;
    const ct = res.headers.get("content-type") || "";
    if (ct.includes("application/json")) {
      try {
        data = await res.json();
      } catch (_) {
        data = null;
      }
    } else {
      const txt = await res.text();
      if (txt) {
        try {
          data = JSON.parse(txt);
        } catch (_) {
          data = { error: txt };
        }
      }
    }
    if (!res.ok) {
      const msg =
        (data && (data.error || data.message)) ||
        `Request failed (${res.status})`;
      if (res.status === 401 && state.auth.authRequired) {
        handleUnauthorized();
      }
      throw new ApiError(msg, res.status, data);
    }
    return data || {};
  }

  async function apiGet(path) {
    const res = await fetch(path, {
      method: "GET",
      credentials: "same-origin",
      headers: buildHeaders(),
    });
    return parseResponse(res);
  }

  async function apiPost(op, body, projectOverride) {
    const proj = projectOverride !== undefined ? projectOverride : state.project;
    const qs = proj ? `?project=${encodeURIComponent(proj)}` : "";
    const writes = !READ_OPS.has(op);
    try {
      const res = await fetch(`/api/${op}${qs}`, {
        method: "POST",
        credentials: "same-origin",
        headers: buildHeaders({ "Content-Type": "application/json" }),
        body: JSON.stringify(body || {}),
      });
      const data = await parseResponse(res);
      if (writes) noteSaveSucceeded();
      return data;
    } catch (err) {
      // A rejected request (4xx) is an answer; a 5xx or no answer at all is a save that did
      // not happen, and that must stay visible.
      if (writes && !(err instanceof ApiError && err.status < 500)) {
        noteSaveFailed(err);
      }
      throw err;
    }
  }

  // =========================================================================
  // Save health: failed saves stay visible, survive a reload, and can be retried
  // =========================================================================

  function errorInfo(err) {
    const body = err && err.body && typeof err.body === "object" ? err.body : {};
    const reached = err instanceof ApiError;
    return {
      message: reached
        ? err.message || "The server could not complete the request."
        : "The server could not be reached.",
      path: typeof body.path === "string" ? body.path : null,
      hint: typeof body.hint === "string" ? body.hint : null,
    };
  }

  function errorDetail(info) {
    if (!info) return "";
    const lines = [info.message];
    if (info.path && !info.message.includes(info.path)) lines.push(info.path);
    if (info.hint) lines.push(info.hint);
    return lines.join("\n");
  }

  function noteSaveFailed(err) {
    state.saveError = errorInfo(err);
    renderSaveHealth();
  }

  function noteSaveSucceeded() {
    if (!state.saveError) return;
    if (state.unsaved.size === 0) {
      state.saveError = null;
      renderSaveHealth();
    } else {
      // Saving works again: send what was held back.
      retryUnsaved();
    }
  }

  function unsavedKey(project) {
    return STORAGE_UNSAVED + project;
  }

  function persistUnsaved() {
    try {
      const key = unsavedKey(state.project);
      if (state.unsaved.size === 0) {
        localStorage.removeItem(key);
      } else {
        localStorage.setItem(key, JSON.stringify(Array.from(state.unsaved.values())));
      }
    } catch (_) {
      // storage unavailable: the edits still live in this tab
    }
  }

  // Unsaved positions from an earlier visit to this project (a reload, a crashed tab).
  function loadStoredUnsaved() {
    state.unsaved = new Map();
    try {
      const list = safeJsonParse(localStorage.getItem(unsavedKey(state.project)) || "");
      if (!Array.isArray(list)) return;
      for (const entry of list) {
        if (entry && typeof entry.id === "string" && entry.patch && typeof entry.patch === "object") {
          state.unsaved.set(entry.id, { id: entry.id, patch: entry.patch, at: entry.at || 0 });
        }
      }
    } catch (_) {
      // ignore storage errors
    }
  }

  // Lays unsaved positions over a board that just came from the server, so a reload or a live
  // update never silently puts a card back where the disk still has it.
  function applyUnsavedTo(cards) {
    if (state.unsaved.size === 0) return;
    const byId = new Map(cards.map((card) => [card.id, card]));
    let dropped = false;
    for (const [id, entry] of Array.from(state.unsaved.entries())) {
      const card = byId.get(id);
      if (card) {
        Object.assign(card, entry.patch);
      } else {
        // The card is gone on the server; there is nothing left to save.
        state.unsaved.delete(id);
        dropped = true;
      }
    }
    if (dropped) persistUnsaved();
  }

  // Sends a card's new position; a failure keeps it queued, marked and stored.
  function saveCardLayout(id, patch) {
    const held = state.unsaved.get(id);
    const merged = Object.assign({}, held ? held.patch : null, patch);
    const entry = { id, patch: merged, at: Date.now() };
    return apiPost("card.update", Object.assign({ id }, merged))
      .then(() => {
        if (state.unsaved.get(id) === entry || state.unsaved.get(id) === held) {
          state.unsaved.delete(id);
          persistUnsaved();
        }
        if (state.unsaved.size === 0) state.saveError = null;
        renderSaveHealth();
      })
      .catch((err) => {
        if (err instanceof ApiError && err.status < 500) {
          // The server answered and said no (card deleted, bad value): nothing to retry.
          state.unsaved.delete(id);
          persistUnsaved();
          renderSaveHealth();
          showToast(err.message || "Could not move card", { color: "var(--danger)" });
          return;
        }
        state.unsaved.set(id, entry);
        persistUnsaved();
        renderSaveHealth();
        scheduleSaveRetry();
      });
  }

  function scheduleSaveRetry() {
    if (state.saveRetryTimer || state.unsaved.size === 0) return;
    state.saveRetryTimer = setTimeout(() => {
      state.saveRetryTimer = null;
      retryUnsaved();
    }, SAVE_RETRY_MS);
  }

  async function retryUnsaved() {
    if (state.retryingSaves || state.unsaved.size === 0) return;
    state.retryingSaves = true;
    renderSaveHealth();
    const project = state.project;
    try {
      for (const entry of Array.from(state.unsaved.values())) {
        if (state.project !== project) return;
        if (state.unsaved.get(entry.id) !== entry) continue;
        try {
          await fetchSave(entry);
          if (state.unsaved.get(entry.id) === entry) state.unsaved.delete(entry.id);
        } catch (err) {
          if (err instanceof ApiError && err.status < 500) {
            state.unsaved.delete(entry.id);
          } else {
            state.saveError = errorInfo(err);
            break; // the same failure would hit every other card
          }
        }
      }
    } finally {
      state.retryingSaves = false;
      if (state.project === project) {
        persistUnsaved();
        if (state.unsaved.size === 0) {
          state.saveError = null;
          showToast("All changes saved");
          retryFailedArtboards();
        } else {
          scheduleSaveRetry();
        }
        renderSaveHealth();
      }
    }
  }

  // One queued save, without going through the save-health hooks in apiPost (retryUnsaved
  // does its own bookkeeping).
  async function fetchSave(entry) {
    const qs = `?project=${encodeURIComponent(state.project)}`;
    const res = await fetch(`/api/card.update${qs}`, {
      method: "POST",
      credentials: "same-origin",
      headers: buildHeaders({ "Content-Type": "application/json" }),
      body: JSON.stringify(Object.assign({ id: entry.id }, entry.patch)),
    });
    return parseResponse(res);
  }

  function unsavedLayoutText() {
    const rows = Array.from(state.unsaved.values()).map((entry) => {
      const card = getCard(entry.id);
      return Object.assign(
        { id: entry.id, code: (card && card.code) || null, title: card ? cardLabel(card) : null },
        entry.patch
      );
    });
    return JSON.stringify({ project: state.project, unsaved: rows }, null, 2);
  }

  async function copyUnsavedLayout() {
    const text = unsavedLayoutText();
    try {
      await navigator.clipboard.writeText(text);
      showToast("Copied the unsaved layout");
    } catch (_) {
      window.prompt("Copy the unsaved layout:", text);
    }
  }

  function dismissSaveHealth() {
    if (state.unsaved.size > 0) {
      const n = state.unsaved.size;
      const ok = window.confirm(
        `Discard ${n} unsaved ${n === 1 ? "change" : "changes"}? The cards go back to where they were last saved.`
      );
      if (!ok) return;
      state.unsaved.clear();
      persistUnsaved();
      state.saveError = null;
      renderSaveHealth();
      loadBoard({ fit: false });
      return;
    }
    state.saveError = null;
    renderSaveHealth();
  }

  function renderSaveHealth() {
    const n = state.unsaved.size;
    const load = state.loadError;
    const visible = Boolean(load) || n > 0 || Boolean(state.saveError);
    dom.saveBanner.classList.toggle("is-hidden", !visible);
    dom.saveBanner.classList.toggle("is-error", Boolean(load));
    if (load) {
      dom.saveBannerTitle.textContent =
        state.cards.length > 0
          ? "Could not reload the board. Showing the last version that loaded."
          : "Could not load the board.";
      dom.saveBannerDetail.textContent = errorDetail(load);
    } else if (n > 0) {
      dom.saveBannerTitle.textContent =
        n === 1 ? "1 change is not saved" : `${n} changes are not saved`;
      dom.saveBannerDetail.textContent =
        errorDetail(state.saveError) ||
        "These positions were not saved earlier. Retry to save them, or discard them.";
    } else if (state.saveError) {
      dom.saveBannerTitle.textContent = "The last change was not saved";
      dom.saveBannerDetail.textContent = errorDetail(state.saveError);
    }
    dom.saveBannerRetry.classList.toggle("is-hidden", !load && n === 0);
    dom.saveBannerRetry.disabled = state.retryingSaves;
    dom.saveBannerRetry.textContent = state.retryingSaves ? "Retrying..." : "Retry";
    dom.saveBannerCopy.classList.toggle("is-hidden", n === 0);
    dom.saveBannerDiscard.classList.toggle("is-hidden", Boolean(load) && n === 0);
    dom.saveBannerDiscard.textContent = n > 0 ? "Discard" : "Dismiss";
    for (const [id, node] of state.cardDom.entries()) {
      node.classList.toggle("is-unsaved", state.unsaved.has(id));
    }
    renderConnStatus();
  }

  async function apiAuthPost(path, body) {
    const res = await fetch(path, {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body || {}),
    });
    return parseResponse(res);
  }

  // =========================================================================
  // Auth Flow
  // =========================================================================

  function showAuthScreen(errorMsg) {
    disconnectSse();
    dom.authScreen.classList.remove("is-hidden");
    dom.authName.value = state.agentName;
    if (errorMsg) {
      dom.authError.textContent = errorMsg;
      dom.authError.classList.remove("is-hidden");
    } else {
      dom.authError.textContent = "";
      dom.authError.classList.add("is-hidden");
    }
    setTimeout(() => dom.authToken.focus(), 30);
  }

  function hideAuthScreen() {
    dom.authScreen.classList.add("is-hidden");
    dom.authToken.value = "";
    dom.authError.classList.add("is-hidden");
  }

  function handleUnauthorized() {
    state.auth.authenticated = false;
    showAuthScreen("Session expired. Please sign in again.");
  }

  async function checkAuthAndBoot() {
    try {
      const me = await apiGet("/api/auth/me");
      state.auth = {
        authRequired: Boolean(me.authRequired),
        authenticated: me.authenticated !== false,
        defaultProject: me.defaultProject || "default",
        publicUrl: me.publicUrl || null,
      };
    } catch (err) {
      if (err instanceof ApiError && err.status === 404) {
        state.auth = {
          authRequired: false,
          authenticated: true,
          defaultProject: "default",
          publicUrl: null,
        };
      } else {
        showToast(err.message || "Could not reach canvas server", { color: "var(--danger)" });
        return;
      }
    }

    dom.btnSignout.classList.toggle("is-hidden", !state.auth.authRequired);

    if (state.auth.authRequired && !state.auth.authenticated) {
      showAuthScreen();
      return;
    }

    hideAuthScreen();
    await bootWorkspace();
  }

  async function onAuthSubmit(e) {
    e.preventDefault();
    const token = dom.authToken.value.trim();
    if (!token) {
      dom.authError.textContent = "Please enter your access token.";
      dom.authError.classList.remove("is-hidden");
      dom.authToken.focus();
      return;
    }
    const name = sanitizeAgentName(dom.authName.value);
    state.agentName = name;
    try {
      localStorage.setItem(STORAGE_AGENT, name);
    } catch (_) {
      // ignore
    }

    dom.authSubmit.disabled = true;
    dom.authError.classList.add("is-hidden");
    try {
      const res = await apiAuthPost("/api/auth/login", { token });
      if (res && res.authenticated !== false) {
        state.auth.authenticated = true;
        hideAuthScreen();
        await bootWorkspace();
      } else {
        dom.authError.textContent = "Invalid access token.";
        dom.authError.classList.remove("is-hidden");
      }
    } catch (err) {
      dom.authError.textContent =
        err.status === 401
          ? "Invalid access token. Please try again."
          : err.message || "Sign in failed.";
      dom.authError.classList.remove("is-hidden");
    } finally {
      dom.authSubmit.disabled = false;
    }
  }

  async function onSignOut() {
    disconnectSse();
    try {
      await apiAuthPost("/api/auth/logout", {});
    } catch (_) {
      // proceed to auth gate regardless
    }
    state.auth.authenticated = false;
    showAuthScreen();
  }

  // =========================================================================
  // Projects & Workspace Boot
  // =========================================================================

  async function loadProjects() {
    try {
      const res = await apiPost("projects.list", {}, "");
      if (Array.isArray(res.projects)) {
        state.projects = res.projects;
      }
    } catch (_) {
      // Fallback if server doesn't list projects yet
      if (!state.projects.length) {
        state.projects = [{ name: state.auth.defaultProject || "default", isDefault: true }];
      }
    }
    renderProjectSelect();
  }

  function renderProjectSelect() {
    dom.projectSelect.textContent = "";
    const list = state.projects.length
      ? state.projects
      : [{ name: state.project || "default", isDefault: true }];
    let hasCurrent = false;
    for (const p of list) {
      const opt = document.createElement("option");
      opt.value = p.name;
      opt.textContent = p.name;
      if (p.name === state.project) {
        opt.selected = true;
        hasCurrent = true;
      }
      dom.projectSelect.appendChild(opt);
    }
    if (!hasCurrent && state.project) {
      const opt = document.createElement("option");
      opt.value = state.project;
      opt.textContent = state.project;
      opt.selected = true;
      dom.projectSelect.appendChild(opt);
    }
  }

  function updatePdfLink() {
    if (!dom.btnPdf) return;
    dom.btnPdf.title = `Export ${state.project} as vector PDF`;
  }

  async function bootWorkspace() {
    await loadProjects();
    const params = new URLSearchParams(window.location.search);
    const requested = (params.get("project") || "").trim();
    const defaultProj =
      state.auth.defaultProject ||
      (state.projects.find((p) => p.isDefault) || state.projects[0] || { name: "default" }).name;
    const initial = requested || defaultProj;
    await switchProject(initial, { fit: true });
  }

  async function switchProject(projectName, opts = {}) {
    if (!projectName) return;
    exitArtboardEdit({ silent: true });
    const sameProject = state.project === projectName && state.cardDom.size > 0;
    state.selectedIds.clear();
    state.deleteUndoStack = [];
    state.deletingIds.clear();
    state.project = projectName;
    state.hasFittedProject = sameProject && state.hasFittedProject;
    renderProjectSelect();
    updatePdfLink();

    try {
      const url = new URL(window.location.href);
      url.searchParams.set("project", projectName);
      window.history.replaceState(null, "", url.toString());
    } catch (_) {
      // ignore
    }

    if (!sameProject) {
      // Another project's cards cannot stand in for this one: clear them. Reloading the same
      // project keeps what is on screen until the new board has actually arrived.
      for (const node of state.cardDom.values()) node.remove();
      state.cardDom.clear();
      for (const node of state.cursorDom.values()) node.remove();
      state.cursorDom.clear();
      dom.edgesGroup.textContent = "";
      dom.pinLeaderGroup.textContent = "";
      state.cards = [];
      state.edges = [];
      state.areas = [];
      state.saveError = null;
      loadStoredUnsaved();
    }

    await loadBoard(opts);
    connectSse();
  }

  // Fetches the board. On failure the last board that loaded stays on screen, with the reason
  // and a Retry in the banner.
  async function loadBoard(opts = {}) {
    const project = state.project;
    try {
      const data = await apiPost("board.get", {});
      if (state.project !== project) return;
      state.loadError = null;
      state.cards = Array.isArray(data.cards) ? data.cards : [];
      state.edges = Array.isArray(data.edges) ? data.edges : [];
      state.areas = Array.isArray(data.areas) ? data.areas : [];
      state.agents = Array.isArray(data.agents) ? data.agents : [];
      state.claims = Array.isArray(data.claims) ? data.claims : [];
      if (data.selection) state.selection = data.selection;
      applyUnsavedTo(state.cards);
      renderBoard();
      renderPresence();
      if (opts.fit !== false) {
        fitAll(false);
        state.hasFittedProject = true;
      }
      retryFailedArtboards();
      if (state.unsaved.size > 0) scheduleSaveRetry();
      if (state.sse && state.sse.readyState === EventSource.CLOSED) connectSse();
    } catch (err) {
      if (state.project !== project) return;
      state.loadError = errorInfo(err);
    }
    renderSaveHealth();
  }

  // =========================================================================
  // Real-time SSE Stream
  // =========================================================================

  function disconnectSse() {
    if (state.sseReconnectTimer) {
      clearTimeout(state.sseReconnectTimer);
      state.sseReconnectTimer = null;
    }
    if (state.sse) {
      state.sse.close();
      state.sse = null;
    }
  }

  function connectSse() {
    disconnectSse();
    setConnStatus("reconnecting");
    const url = `/api/events?project=${encodeURIComponent(state.project)}`;
    const es = new EventSource(url, { withCredentials: true });
    state.sse = es;

    es.addEventListener("open", () => {
      setConnStatus("live");
    });

    es.addEventListener("error", () => {
      if (state.sse !== es) return;
      setConnStatus("reconnecting");
      // The browser retries a dropped stream by itself, but gives up for good when the server
      // answers with an error (for example while the board cannot be read). Try again then.
      if (es.readyState === EventSource.CLOSED && !state.sseReconnectTimer) {
        state.sseReconnectTimer = setTimeout(() => {
          state.sseReconnectTimer = null;
          if (state.sse === es) connectSse();
        }, 5000);
      }
      // Check if session expired when auth is enabled
      if (state.auth.authRequired) {
        apiGet("/api/auth/me")
          .then((me) => {
            if (me.authRequired && !me.authenticated) {
              handleUnauthorized();
            }
          })
          .catch(() => {});
      }
    });

    es.addEventListener("ping", () => {
      setConnStatus("live");
    });

    es.addEventListener("board", (evt) => {
      setConnStatus("live");
      const payload = safeJsonParse(evt.data);
      if (!payload || !payload.board) return;
      if (payload.project && payload.project !== state.project) return;
      const prevEditCard = state.edit.cardId ? getCard(state.edit.cardId) : null;
      const prevRev = prevEditCard ? prevEditCard.revision : null;

      state.cards = Array.isArray(payload.board.cards) ? payload.board.cards : [];
      state.edges = Array.isArray(payload.board.edges) ? payload.board.edges : [];
      state.areas = Array.isArray(payload.areas) ? payload.areas : [];
      // A snapshot is the board as saved: positions still waiting to be saved go back on top.
      applyUnsavedTo(state.cards);
      if (state.loadError) {
        state.loadError = null;
      }

      // Prune deleted IDs from selection
      const validIds = new Set(state.cards.map((c) => c.id));
      for (const id of Array.from(state.selectedIds)) {
        if (!validIds.has(id)) state.selectedIds.delete(id);
      }

      renderBoard();
      if (!state.hasFittedProject && state.cards.length > 0) {
        fitAll(false);
        state.hasFittedProject = true;
      }

      if (state.edit.cardId) {
        const nextCard = getCard(state.edit.cardId);
        if (!nextCard) {
          exitArtboardEdit({ silent: true });
        } else if (nextCard.revision && nextCard.revision !== prevRev) {
          refreshActiveInspect(state.edit.selectedEl && state.edit.selectedEl.selector);
        }
      }
    });

    es.addEventListener("artboard_reloaded", (evt) => {
      setConnStatus("live");
      const payload = safeJsonParse(evt.data);
      if (!payload) return;
      if (payload.project && payload.project !== state.project) return;
      const cardId = payload.card_id || payload.cardId;
      const revision = payload.revision;
      if (!cardId) return;
      const card = getCard(cardId);
      if (card) {
        if (revision) card.revision = revision;
        const node = state.cardDom.get(cardId);
        if (node) {
          const img = node.querySelector(".artboard-img");
          const frame = node.querySelector(".artboard-frame");
          if (img && frame) {
            updateArtboardImage(img, frame, card, true);
          }
        }
      }
      if (state.edit.cardId === cardId) {
        refreshActiveInspect(state.edit.selectedEl && state.edit.selectedEl.selector);
      }
    });

    es.addEventListener("presence", (evt) => {
      setConnStatus("live");
      const payload = safeJsonParse(evt.data);
      if (!payload) return;
      if (payload.project && payload.project !== state.project) return;
      state.agents = Array.isArray(payload.agents) ? payload.agents : [];
      state.claims = Array.isArray(payload.claims) ? payload.claims : [];
      renderPresence();
      updateCardsPresenceChrome();
    });

    es.addEventListener("selection", (evt) => {
      const payload = safeJsonParse(evt.data);
      if (!payload || !payload.selection) return;
      if (payload.project && payload.project !== state.project) return;
      state.selection = payload.selection;
    });

    es.addEventListener("broadcast", (evt) => {
      const payload = safeJsonParse(evt.data);
      if (!payload || !payload.message) return;
      if (payload.project && payload.project !== state.project) return;
      const msg = payload.message;
      showToast(msg.text || "", {
        agent: msg.agent || "Agent",
        color: agentColorOf(msg.agent),
        cardId: msg.cardId || null,
        duration: 9000,
      });
    });
  }

  function safeJsonParse(raw) {
    try {
      return JSON.parse(raw);
    } catch (_) {
      return null;
    }
  }

  // =========================================================================
  // Camera, Adaptive Dot Grid & Scale Buckets
  // =========================================================================

  function applyCamera() {
    const { x, y, z } = state.camera;
    const invZ = 1 / z;
    const titleScale = clamp(invZ, 0.75, 2.35);
    dom.stage.style.transform = `translate3d(${x}px, ${y}px, 0) scale(${z})`;
    dom.stage.style.setProperty("--inv-z", String(invZ));
    dom.stage.style.setProperty("--title-scale", String(titleScale));
    dom.stage.style.setProperty("--title-max-w-pct", `${(100 / titleScale).toFixed(4)}%`);

    // Adaptive dot-grid spacing: keep screen dot spacing cleanly between 16px and 38px
    let step = 32;
    while (step * z < 16) step *= 2;
    while (step * z > 38) step /= 2;
    const sizePx = step * z;
    const gx = ((x % sizePx) + sizePx) % sizePx;
    const gy = ((y % sizePx) + sizePx) % sizePx;
    const dotR = z < 0.28 ? 0.9 : 1.15;

    dom.viewport.style.setProperty("--grid-size", `${sizePx.toFixed(2)}px`);
    dom.viewport.style.setProperty("--grid-x", `${gx.toFixed(2)}px`);
    dom.viewport.style.setProperty("--grid-y", `${gy.toFixed(2)}px`);
    dom.viewport.style.setProperty("--grid-dot-r", `${dotR}px`);

    dom.btnZoomReset.textContent = `${Math.round(z * 100)}%`;

    scheduleArtboardScaleRefresh();
  }

  function scheduleArtboardScaleRefresh() {
    if (state.zoomBucketTimer) clearTimeout(state.zoomBucketTimer);
    state.zoomBucketTimer = setTimeout(() => {
      state.zoomBucketTimer = null;
      const bucket = currentScaleBucket();
      for (const card of state.cards) {
        if (card.kind !== "artboard") continue;
        const node = state.cardDom.get(card.id);
        if (!node) continue;
        const img = node.querySelector(".artboard-img");
        const frame = node.querySelector(".artboard-frame");
        if (img && frame && img.dataset.bucket !== String(bucket)) {
          updateArtboardImage(img, frame, card, false);
        }
      }
    }, 180);
  }

  function cancelCameraAnim() {
    if (state.cameraAnim) {
      cancelAnimationFrame(state.cameraAnim);
      state.cameraAnim = null;
    }
  }

  function animateCameraTo(target, durationMs = 260) {
    cancelCameraAnim();
    const start = { x: state.camera.x, y: state.camera.y, z: state.camera.z };
    const t0 = performance.now();
    const step = (now) => {
      const p = clamp((now - t0) / durationMs, 0, 1);
      const ease = 1 - Math.pow(1 - p, 3);
      state.camera.x = start.x + (target.x - start.x) * ease;
      state.camera.y = start.y + (target.y - start.y) * ease;
      state.camera.z = start.z + (target.z - start.z) * ease;
      applyCamera();
      if (p < 1) {
        state.cameraAnim = requestAnimationFrame(step);
      } else {
        state.cameraAnim = null;
      }
    };
    state.cameraAnim = requestAnimationFrame(step);
  }

  function zoomAroundScreenPoint(factor, clientX, clientY) {
    cancelCameraAnim();
    const rect = dom.viewport.getBoundingClientRect();
    const sx = clientX - rect.left;
    const sy = clientY - rect.top;
    const oldZ = state.camera.z;
    const newZ = clamp(oldZ * factor, MIN_ZOOM, MAX_ZOOM);
    const ratio = newZ / oldZ;
    state.camera.x = sx - (sx - state.camera.x) * ratio;
    state.camera.y = sy - (sy - state.camera.y) * ratio;
    state.camera.z = newZ;
    applyCamera();
  }

  function resetZoomTo100() {
    const rect = dom.viewport.getBoundingClientRect();
    const cx = rect.width * 0.5;
    const cy = rect.height * 0.5;
    const wx = (cx - state.camera.x) / state.camera.z;
    const wy = (cy - state.camera.y) / state.camera.z;
    animateCameraTo({ x: cx - wx, y: cy - wy, z: 1.0 }, 200);
  }

  function computeFitCamera(cards, padTop = 92, padBottom = 88, padSide = 72) {
    const rect = dom.viewport.getBoundingClientRect();
    const vw = Math.max(200, rect.width);
    const vh = Math.max(200, rect.height);
    if (!cards.length) {
      return { x: vw * 0.15, y: vh * 0.15, z: 0.65 };
    }
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const c of cards) {
      minX = Math.min(minX, c.x);
      minY = Math.min(minY, c.y - 28);
      maxX = Math.max(maxX, c.x + Math.max(c.w || 100, 1));
      maxY = Math.max(maxY, c.y + Math.max(c.h || 100, 1));
    }
    const bw = Math.max(100, maxX - minX);
    const bh = Math.max(100, maxY - minY);
    const availW = Math.max(120, vw - padSide * 2);
    const availH = Math.max(120, vh - padTop - padBottom);
    const z = clamp(Math.min(availW / bw, availH / bh), MIN_ZOOM, 1.35);
    const cx = (minX + maxX) * 0.5;
    const cy = (minY + maxY) * 0.5;
    const centerScreenX = vw * 0.5;
    const centerScreenY = padTop + availH * 0.5;
    return {
      x: centerScreenX - cx * z,
      y: centerScreenY - cy * z,
      z,
    };
  }

  function fitAll(animate = true) {
    const target = computeFitCamera(state.cards);
    if (animate) {
      animateCameraTo(target, 280);
    } else {
      cancelCameraAnim();
      state.camera = target;
      applyCamera();
    }
  }

  function focusCard(cardId, opts = {}) {
    const card = getCard(cardId);
    if (!card) return;
    const rect = dom.viewport.getBoundingClientRect();
    const inspectorW =
      opts.accountForInspector && window.innerWidth > 720 ? 324 : 0;
    const availW = Math.max(160, rect.width - inspectorW - 110);
    const availH = Math.max(160, rect.height - 170);
    const z = clamp(
      Math.min(availW / Math.max(card.w, 120), availH / Math.max(card.h, 120)),
      0.25,
      1.6
    );
    const cx = card.x + card.w * 0.5;
    const cy = card.y + card.h * 0.5;
    const targetX = (rect.width - inspectorW) * 0.5 - cx * z;
    const targetY = rect.height * 0.5 - cy * z;
    animateCameraTo({ x: targetX, y: targetY, z }, 280);
  }

  function focusPoint(wx, wy) {
    const rect = dom.viewport.getBoundingClientRect();
    const z = clamp(state.camera.z, 0.45, 1.25);
    animateCameraTo(
      {
        x: rect.width * 0.5 - wx * z,
        y: rect.height * 0.5 - wy * z,
        z,
      },
      260
    );
  }

  // =========================================================================
  // Flicker-free Artboard Image Loader
  // =========================================================================

  function updateArtboardImage(img, frame, card, forceReload) {
    const bucket = currentScaleBucket();
    const nextUrl = artboardRenderUrl(card, bucket);
    if (!forceReload && img.dataset.currentUrl === nextUrl) {
      return;
    }
    if (!forceReload && img.dataset.pendingUrl === nextUrl) {
      return;
    }
    // A render that just failed is not asked for again on every repaint.
    if (
      !forceReload &&
      img.dataset.failedUrl === nextUrl &&
      Date.now() - Number(img.dataset.failedAt || 0) < RENDER_RETRY_MS
    ) {
      return;
    }
    img.dataset.pendingUrl = nextUrl;
    img.dataset.bucket = String(bucket);

    const loaded = () => {
      if (img.dataset.pendingUrl !== nextUrl) return;
      img.dataset.currentUrl = nextUrl;
      delete img.dataset.pendingUrl;
      delete img.dataset.failedUrl;
      frame.classList.remove("is-loading");
      clearArtboardError(frame);
    };
    const failed = () => {
      if (img.dataset.pendingUrl !== nextUrl) return;
      // Forget the pending URL, or the same request would be skipped forever.
      delete img.dataset.pendingUrl;
      img.dataset.failedUrl = nextUrl;
      img.dataset.failedAt = String(Date.now());
      frame.classList.remove("is-loading");
      showArtboardError(img, frame, card.id, nextUrl);
    };

    if (!img.dataset.currentUrl) {
      frame.classList.add("is-loading");
      img.onload = loaded;
      img.onerror = failed;
      img.src = nextUrl;
      return;
    }

    // Offscreen preload -> swap on onload for zero flicker
    const pre = new Image();
    pre.decoding = "async";
    pre.onload = () => {
      if (img.dataset.pendingUrl === nextUrl) {
        img.onload = null;
        img.onerror = null;
        img.src = nextUrl;
        loaded();
      }
    };
    pre.onerror = failed;
    pre.src = nextUrl;
  }

  // An artboard that could not be rendered says so on the card, with the server's reason and a
  // Retry. If an older picture is on screen it stays, under a note that it is out of date.
  function showArtboardError(img, frame, cardId, url) {
    let box = frame.querySelector(".artboard-error");
    if (!box) {
      box = document.createElement("div");
      box.className = "artboard-error";
      const title = document.createElement("div");
      title.className = "artboard-error-title";
      const detail = document.createElement("div");
      detail.className = "artboard-error-detail";
      const retry = document.createElement("button");
      retry.type = "button";
      retry.className = "artboard-retry";
      retry.textContent = "Retry";
      retry.addEventListener("pointerdown", (e) => e.stopPropagation());
      retry.addEventListener("click", (e) => {
        e.stopPropagation();
        const card = getCard(cardId);
        if (card) updateArtboardImage(img, frame, card, true);
      });
      box.append(title, detail, retry);
      frame.appendChild(box);
    }
    frame.classList.add("is-failed");
    box.querySelector(".artboard-error-title").textContent = img.dataset.currentUrl
      ? "Could not refresh this artboard"
      : "Could not render this artboard";
    const detail = box.querySelector(".artboard-error-detail");
    detail.textContent = "";
    // An <img> cannot say why it failed; ask the same URL for the server's reason.
    fetch(url, { credentials: "same-origin", headers: buildHeaders() })
      .then((res) => (res.ok ? null : res.json().catch(() => null)))
      .then((body) => {
        if (!box.isConnected || img.dataset.failedUrl !== url) return;
        if (body && body.error) {
          detail.textContent = body.code === "permission_denied"
            ? `${body.error} Access to the file was refused.`
            : body.error;
        }
      })
      .catch(() => {
        if (box.isConnected && img.dataset.failedUrl === url) {
          detail.textContent = "The server could not be reached.";
        }
      });
  }

  function clearArtboardError(frame) {
    frame.classList.remove("is-failed");
    const box = frame.querySelector(".artboard-error");
    if (box) box.remove();
  }

  function retryFailedArtboards() {
    for (const [id, node] of state.cardDom.entries()) {
      const frame = node.querySelector(".artboard-frame.is-failed");
      const img = node.querySelector(".artboard-img");
      const card = getCard(id);
      if (frame && img && card) updateArtboardImage(img, frame, card, true);
    }
  }

  // =========================================================================
  // Card, Edge, Presence & Edit Overlay Rendering
  // =========================================================================

  function renderBoard() {
    const seen = new Set();
    const draggingCardId =
      state.gesture && state.gesture.type === "cardDrag" ? state.gesture.cardId : null;
    let artboardTotal = 0;

    for (const card of state.cards) {
      seen.add(card.id);
      if (card.kind === "artboard") artboardTotal += 1;

      let el = state.cardDom.get(card.id);
      if (!el || el.dataset.kind !== card.kind) {
        if (el) el.remove();
        el = createCardElement(card);
        state.cardDom.set(card.id, el);
        if (card.kind === "area") {
          dom.layerAreas.appendChild(el);
        } else {
          dom.layerCards.appendChild(el);
        }
      }

      const drawX = draggingCardId === card.id ? state.gesture.curX : card.x;
      const drawY = draggingCardId === card.id ? state.gesture.curY : card.y;
      el.style.transform = `translate3d(${drawX}px, ${drawY}px, 0)`;
      el.style.width = `${Math.max(card.w || 160, 1)}px`;
      el.style.height = `${Math.max(card.h || 80, 1)}px`;

      updateCardContent(el, card);
    }

    for (const [id, node] of state.cardDom.entries()) {
      if (!seen.has(id)) {
        node.remove();
        state.cardDom.delete(id);
      }
    }

    dom.artboardCount.textContent =
      artboardTotal === 1 ? "1 artboard" : `${artboardTotal} artboards`;

    updateCardsSelectionAndModeClasses();
    updateCardsPresenceChrome();
    renderEdges();
    renderEditOverlay();
  }

  function createCardElement(card) {
    const el = document.createElement("div");
    el.className = `card card-${card.kind}`;
    el.dataset.cardId = card.id;
    el.dataset.kind = card.kind;

    if (card.kind === "artboard") {
      const strip = document.createElement("div");
      strip.className = "card-title-strip";

      const code = document.createElement("span");
      code.className = "code-pill is-hidden";

      const title = document.createElement("span");
      title.className = "card-title-text";

      const dots = document.createElement("span");
      dots.className = "card-agent-dots";

      const claimBadge = document.createElement("span");
      claimBadge.className = "claim-badge is-hidden";

      strip.append(code, title, dots, claimBadge);

      const frame = document.createElement("div");
      frame.className = "artboard-frame is-loading";

      const img = document.createElement("img");
      img.className = "artboard-img";
      img.alt = cardLabel(card);
      img.draggable = false;
      frame.appendChild(img);

      el.append(strip, frame);
    } else if (card.kind === "note" || card.kind === "idea") {
      const header = document.createElement("div");
      header.className = "note-header is-hidden";
      const code = document.createElement("span");
      code.className = "code-pill is-hidden";
      const title = document.createElement("span");
      title.className = "note-title";
      header.append(code, title);

      const body = document.createElement("div");
      body.className = "note-body";

      const footer = document.createElement("div");
      footer.className = "note-footer is-hidden";

      el.append(header, body, footer);
    } else if (card.kind === "area") {
      const tab = document.createElement("div");
      tab.className = "area-tab";
      el.appendChild(tab);
    } else if (card.kind === "image") {
      const strip = document.createElement("div");
      strip.className = "card-title-strip";
      const code = document.createElement("span");
      code.className = "code-pill is-hidden";
      const title = document.createElement("span");
      title.className = "card-title-text";
      strip.append(code, title);

      const img = document.createElement("img");
      img.className = "card-image-el";
      img.draggable = false;

      el.append(strip, img);
    } else if (card.kind === "shape") {
      const svg = document.createElementNS(SVG_NS, "svg");
      svg.classList.add("shape-svg");
      const label = document.createElement("div");
      label.className = "shape-label";
      el.append(svg, label);
    } else if (card.kind === "ink") {
      const svg = document.createElementNS(SVG_NS, "svg");
      svg.classList.add("ink-svg");
      el.appendChild(svg);
    }

    return el;
  }

  function updateCardContent(el, card) {
    if (card.kind === "artboard") {
      const codeEl = el.querySelector(".code-pill");
      const titleEl = el.querySelector(".card-title-text");
      const frame = el.querySelector(".artboard-frame");
      const img = el.querySelector(".artboard-img");

      if (card.code) {
        codeEl.textContent = card.code;
        codeEl.classList.remove("is-hidden");
      } else {
        codeEl.classList.add("is-hidden");
      }
      const label = cardLabel(card);
      titleEl.textContent = label;
      titleEl.title = label;
      img.alt = label;
      updateArtboardImage(img, frame, card, false);
    } else if (card.kind === "note" || card.kind === "idea") {
      const sig = JSON.stringify([
        card.code || "",
        card.title || "",
        card.text || "",
        card.pin ? [card.pin.tag, card.pin.line] : null,
        card.picked || "",
        card.answered || [],
      ]);
      if (el.dataset.sig === sig) return;
      el.dataset.sig = sig;

      const header = el.querySelector(".note-header");
      const codeEl = header.querySelector(".code-pill");
      const titleEl = header.querySelector(".note-title");
      const body = el.querySelector(".note-body");
      const footer = el.querySelector(".note-footer");

      if (card.code || card.title) {
        header.classList.remove("is-hidden");
        codeEl.textContent = card.code || "";
        codeEl.classList.toggle("is-hidden", !card.code);
        titleEl.textContent = card.title || "";
      } else {
        header.classList.add("is-hidden");
      }

      renderMentionText(body, card.text || "");

      footer.textContent = "";
      if (card.pin) {
        const pinPill = document.createElement("span");
        pinPill.className = "note-meta-pill";
        pinPill.textContent = `pin · ${card.pin.tag || "el"}${card.pin.line ? ` L${card.pin.line}` : ""}`;
        footer.appendChild(pinPill);
      }
      if (card.answered && card.answered.length > 0) {
        const ansPill = document.createElement("span");
        ansPill.className = "note-meta-pill is-done";
        ansPill.textContent = `done · ${card.answered.join(", ")}`;
        footer.appendChild(ansPill);
      } else if (card.picked) {
        const pickPill = document.createElement("span");
        pickPill.className = "note-meta-pill";
        pickPill.textContent = `picked · ${card.picked}`;
        footer.appendChild(pickPill);
      }
      footer.classList.toggle("is-hidden", footer.childNodes.length === 0);
    } else if (card.kind === "area") {
      const tab = el.querySelector(".area-tab");
      tab.textContent = card.title || card.text || "Area";
    } else if (card.kind === "image") {
      const codeEl = el.querySelector(".code-pill");
      const titleEl = el.querySelector(".card-title-text");
      const img = el.querySelector(".card-image-el");
      if (card.code) {
        codeEl.textContent = card.code;
        codeEl.classList.remove("is-hidden");
      } else {
        codeEl.classList.add("is-hidden");
      }
      const label = cardLabel(card);
      titleEl.textContent = label;
      titleEl.title = label;
      const url = resolveImageUrl(card, state.project);
      if (url && img.dataset.src !== url) {
        img.dataset.src = url;
        img.src = url;
        img.alt = label;
      }
    } else if (card.kind === "shape") {
      renderShapeCard(el, card);
    } else if (card.kind === "ink") {
      renderInkCard(el, card);
    }
  }

  function renderShapeCard(el, card) {
    const sig = JSON.stringify([
      card.figure || "rect",
      card.color || "ink",
      Boolean(card.fill),
      card.w,
      card.h,
      card.text || card.title || "",
      card.points || null,
      state.theme,
    ]);
    if (el.dataset.sig === sig) return;
    el.dataset.sig = sig;

    const svg = el.querySelector(".shape-svg");
    const label = el.querySelector(".shape-label");
    svg.textContent = "";
    const w = Math.max(card.w || 120, 4);
    const h = Math.max(card.h || 80, 4);
    svg.setAttribute("viewBox", `0 0 ${w} ${h}`);

    const stroke = inkColorValue(card.color);
    const fill = card.fill ? `${stroke}26` : "none";
    const fig = card.figure || "rect";

    if (fig === "ellipse") {
      const node = document.createElementNS(SVG_NS, "ellipse");
      node.setAttribute("cx", String(w / 2));
      node.setAttribute("cy", String(h / 2));
      node.setAttribute("rx", String(Math.max(w / 2 - 2, 1)));
      node.setAttribute("ry", String(Math.max(h / 2 - 2, 1)));
      node.setAttribute("stroke", stroke);
      node.setAttribute("stroke-width", "2.2");
      node.setAttribute("fill", fill);
      svg.appendChild(node);
    } else if (fig === "triangle") {
      const node = document.createElementNS(SVG_NS, "polygon");
      node.setAttribute("points", `${w / 2},2 ${w - 2},${h - 2} 2,${h - 2}`);
      node.setAttribute("stroke", stroke);
      node.setAttribute("stroke-width", "2.2");
      node.setAttribute("stroke-linejoin", "round");
      node.setAttribute("fill", fill);
      svg.appendChild(node);
    } else if (fig === "diamond") {
      const node = document.createElementNS(SVG_NS, "polygon");
      node.setAttribute("points", `${w / 2},2 ${w - 2},${h / 2} ${w / 2},${h - 2} 2,${h / 2}`);
      node.setAttribute("stroke", stroke);
      node.setAttribute("stroke-width", "2.2");
      node.setAttribute("stroke-linejoin", "round");
      node.setAttribute("fill", fill);
      svg.appendChild(node);
    } else if (fig === "star") {
      const pts = [];
      const cx = w / 2;
      const cy = h / 2;
      const rx = w / 2 - 3;
      const ry = h / 2 - 3;
      for (let i = 0; i < 10; i += 1) {
        const ang = -Math.PI / 2 + (i * Math.PI) / 5;
        const r = i % 2 === 0 ? 1 : 0.45;
        pts.push(`${(cx + Math.cos(ang) * rx * r).toFixed(1)},${(cy + Math.sin(ang) * ry * r).toFixed(1)}`);
      }
      const node = document.createElementNS(SVG_NS, "polygon");
      node.setAttribute("points", pts.join(" "));
      node.setAttribute("stroke", stroke);
      node.setAttribute("stroke-width", "2.2");
      node.setAttribute("stroke-linejoin", "round");
      node.setAttribute("fill", fill);
      svg.appendChild(node);
    } else if (fig === "line" || fig === "arrow") {
      const pts = Array.isArray(card.points) && card.points.length >= 4
        ? card.points
        : [0, h / 2, w, h / 2];
      const line = document.createElementNS(SVG_NS, "line");
      line.setAttribute("x1", String(pts[0]));
      line.setAttribute("y1", String(pts[1]));
      line.setAttribute("x2", String(pts[2]));
      line.setAttribute("y2", String(pts[3]));
      line.setAttribute("stroke", stroke);
      line.setAttribute("stroke-width", "2.4");
      line.setAttribute("stroke-linecap", "round");
      if (fig === "arrow") {
        line.style.color = stroke;
        line.setAttribute("marker-end", "url(#edge-arrow)");
      }
      svg.appendChild(line);
    } else {
      const node = document.createElementNS(SVG_NS, "rect");
      node.setAttribute("x", "1.5");
      node.setAttribute("y", "1.5");
      node.setAttribute("width", String(Math.max(w - 3, 1)));
      node.setAttribute("height", String(Math.max(h - 3, 1)));
      node.setAttribute("rx", "10");
      node.setAttribute("stroke", stroke);
      node.setAttribute("stroke-width", "2.2");
      node.setAttribute("fill", fill);
      svg.appendChild(node);
    }

    label.textContent = card.text || card.title || "";
  }

  function renderInkCard(el, card) {
    const sig = JSON.stringify([card.points || [], card.color || "ink", card.ink || "pen", state.theme]);
    if (el.dataset.sig === sig) return;
    el.dataset.sig = sig;

    const svg = el.querySelector(".ink-svg");
    svg.textContent = "";
    const pts = Array.isArray(card.points) ? card.points : [];
    if (pts.length < 4) return;
    const pairs = [];
    for (let i = 0; i + 1 < pts.length; i += 2) {
      pairs.push(`${pts[i].toFixed(1)},${pts[i + 1].toFixed(1)}`);
    }
    const poly = document.createElementNS(SVG_NS, "polyline");
    poly.setAttribute("points", pairs.join(" "));
    poly.setAttribute("fill", "none");
    poly.setAttribute("stroke", inkColorValue(card.color));
    poly.setAttribute("stroke-linecap", "round");
    poly.setAttribute("stroke-linejoin", "round");
    if (card.ink === "marker") {
      poly.setAttribute("stroke-width", "12");
      poly.setAttribute("stroke-opacity", "0.42");
    } else {
      poly.setAttribute("stroke-width", "3");
      poly.setAttribute("stroke-opacity", "0.95");
    }
    svg.appendChild(poly);
  }

  function updateCardsSelectionAndModeClasses() {
    const editId = state.edit.cardId;
    for (const card of state.cards) {
      const el = state.cardDom.get(card.id);
      if (!el) continue;
      el.classList.toggle("is-selected", state.selectedIds.has(card.id) && !editId);
      el.classList.toggle("is-active-edit", editId === card.id);
      el.classList.toggle("is-dimmed", Boolean(editId && editId !== card.id));
    }
  }

  function updateCardsPresenceChrome() {
    for (const card of state.cards) {
      const el = state.cardDom.get(card.id);
      if (!el) continue;

      const claim = getClaimForCard(card.id);
      el.classList.toggle("is-claimed", Boolean(claim));
      if (claim) {
        el.style.setProperty("--claim-color", agentColorOf(claim.agent));
      } else {
        el.style.removeProperty("--claim-color");
      }

      if (card.kind === "artboard") {
        const dots = el.querySelector(".card-agent-dots");
        const claimBadge = el.querySelector(".claim-badge");

        if (dots) {
          dots.textContent = "";
          const onCard = state.agents.filter((a) => a.cardId === card.id);
          for (const ag of onCard) {
            const dot = document.createElement("span");
            dot.className = "card-agent-dot";
            dot.style.backgroundColor = ag.color || agentColorOf(ag.name);
            dot.title = `${ag.name} (${STATUS_LABELS[ag.status] || ag.status || "active"})`;
            dots.appendChild(dot);
          }
        }

        if (claimBadge) {
          if (claim) {
            if (claimBadge.dataset.agent !== claim.agent) {
              claimBadge.textContent = "";
              const lockSvg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
              lockSvg.setAttribute("viewBox", "0 0 12 12");
              lockSvg.setAttribute("width", "10");
              lockSvg.setAttribute("height", "10");
              lockSvg.setAttribute("fill", "none");
              lockSvg.setAttribute("stroke", "currentColor");
              lockSvg.setAttribute("stroke-width", "1.4");
              lockSvg.setAttribute("aria-hidden", "true");
              lockSvg.style.marginRight = "4px";
              lockSvg.style.verticalAlign = "-1px";
              const rect = document.createElementNS("http://www.w3.org/2000/svg", "rect");
              rect.setAttribute("x", "2.2");
              rect.setAttribute("y", "5.4");
              rect.setAttribute("width", "7.6");
              rect.setAttribute("height", "5.2");
              rect.setAttribute("rx", "1.4");
              const arc = document.createElementNS("http://www.w3.org/2000/svg", "path");
              arc.setAttribute("d", "M3.8 5.4V3.8a2.2 2.2 0 0 1 4.4 0v1.6");
              lockSvg.appendChild(rect);
              lockSvg.appendChild(arc);
              claimBadge.appendChild(lockSvg);
              claimBadge.appendChild(document.createTextNode(claim.agent));
              claimBadge.dataset.agent = claim.agent;
            }
            claimBadge.style.setProperty("--claim-color", agentColorOf(claim.agent));
            claimBadge.classList.remove("is-hidden");
          } else {
            delete claimBadge.dataset.agent;
            claimBadge.classList.add("is-hidden");
          }
        }
      }
    }
  }

  function cardLiveRect(card) {
    if (state.gesture && state.gesture.type === "cardDrag" && state.gesture.cardId === card.id) {
      return { x: state.gesture.curX, y: state.gesture.curY, w: card.w, h: card.h };
    }
    return { x: card.x, y: card.y, w: card.w, h: card.h };
  }

  function edgeEndpoints(a, b) {
    const acx = a.x + a.w * 0.5;
    const acy = a.y + a.h * 0.5;
    const bcx = b.x + b.w * 0.5;
    const bcy = b.y + b.h * 0.5;
    const dx = bcx - acx;
    const dy = bcy - acy;

    let x1, y1, x2, y2, c1x, c1y, c2x, c2y;
    if (Math.abs(dx) >= Math.abs(dy)) {
      const sign = dx >= 0 ? 1 : -1;
      x1 = sign > 0 ? a.x + a.w : a.x;
      y1 = acy;
      x2 = sign > 0 ? b.x : b.x + b.w;
      y2 = bcy;
      const bend = clamp(Math.abs(x2 - x1) * 0.45, 36, 180);
      c1x = x1 + sign * bend;
      c1y = y1;
      c2x = x2 - sign * bend;
      c2y = y2;
    } else {
      const sign = dy >= 0 ? 1 : -1;
      x1 = acx;
      y1 = sign > 0 ? a.y + a.h : a.y;
      x2 = bcx;
      y2 = sign > 0 ? b.y : b.y + b.h;
      const bend = clamp(Math.abs(y2 - y1) * 0.45, 36, 180);
      c1x = x1;
      c1y = y1 + sign * bend;
      c2x = x2;
      c2y = y2 - sign * bend;
    }
    return `M ${x1.toFixed(1)} ${y1.toFixed(1)} C ${c1x.toFixed(1)} ${c1y.toFixed(1)}, ${c2x.toFixed(1)} ${c2y.toFixed(1)}, ${x2.toFixed(1)} ${y2.toFixed(1)}`;
  }

  function pinWorldPoint(pin) {
    const ab = getCard(pin.artboardId);
    if (!ab || !pin.rect) return null;
    const r = cardLiveRect(ab);
    const vp = ab.viewport || [1920, 1080];
    const sx = r.w / Math.max(vp[0] || 1920, 1);
    const sy = r.h / Math.max(vp[1] || 1080, 1);
    return {
      x: r.x + (pin.rect.x + pin.rect.w * 0.5) * sx,
      y: r.y + (pin.rect.y + pin.rect.h * 0.5) * sy,
    };
  }

  function renderEdges() {
    dom.edgesGroup.textContent = "";
    const byId = new Map();
    for (const c of state.cards) byId.set(c.id, cardLiveRect(c));

    for (const edge of state.edges) {
      const a = byId.get(edge.from);
      const b = byId.get(edge.to);
      if (!a || !b) continue;
      const path = document.createElementNS(SVG_NS, "path");
      path.setAttribute("class", "edge-path");
      path.setAttribute("d", edgeEndpoints(a, b));
      path.setAttribute("marker-end", "url(#edge-arrow)");
      dom.edgesGroup.appendChild(path);
    }

    // Pin leader line when a pinned note is selected
    dom.pinLeaderGroup.textContent = "";
    for (const selId of state.selectedIds) {
      const note = getCard(selId);
      if (!note || !note.pin) continue;
      const target = pinWorldPoint(note.pin);
      if (!target) continue;
      const nr = cardLiveRect(note);
      const ncx = nr.x + nr.w * 0.5;
      const ncy = nr.y + nr.h * 0.5;
      const startX = target.x < ncx ? nr.x : nr.x + nr.w;
      const startY = ncy;
      const midX = (startX + target.x) * 0.5;

      const leader = document.createElementNS(SVG_NS, "path");
      leader.setAttribute("class", "pin-leader-path");
      leader.setAttribute(
        "d",
        `M ${startX.toFixed(1)} ${startY.toFixed(1)} C ${midX.toFixed(1)} ${startY.toFixed(1)}, ${midX.toFixed(1)} ${target.y.toFixed(1)}, ${target.x.toFixed(1)} ${target.y.toFixed(1)}`
      );
      dom.pinLeaderGroup.appendChild(leader);

      const dot = document.createElementNS(SVG_NS, "circle");
      dot.setAttribute("class", "pin-leader-dot");
      dot.setAttribute("cx", target.x.toFixed(1));
      dot.setAttribute("cy", target.y.toFixed(1));
      dot.setAttribute("r", "6");
      dom.pinLeaderGroup.appendChild(dot);
    }
  }

  function renderPresence() {
    // 1. Top-right overlapping avatar stack + N live pill
    dom.agentAvatars.textContent = "";
    const agents = state.agents;
    const count = agents.length;

    dom.liveCountPill.classList.toggle("is-hidden", count === 0);
    dom.presenceSep.classList.toggle("is-hidden", count === 0);
    dom.liveCountText.textContent = `${count} live`;

    for (const ag of agents) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "agent-avatar";
      if (ag.status && ag.status !== "idle") {
        btn.classList.add("is-active");
      }
      const col = ag.color || agentColorOf(ag.name);
      btn.style.setProperty("--agent-color", col);
      btn.textContent = (ag.name || "?").trim().charAt(0).toUpperCase() || "?";
      const statusTxt = STATUS_LABELS[ag.status] || ag.status || "idle";
      btn.title = `${ag.name} · ${statusTxt}${ag.note ? ` — ${ag.note}` : ""}`;
      btn.addEventListener("click", () => {
        if (ag.cardId && getCard(ag.cardId)) {
          focusCard(ag.cardId);
          showToast(`Centered on ${ag.name}`, { color: col });
        } else if (ag.cursor && Number.isFinite(ag.cursor.x) && Number.isFinite(ag.cursor.y)) {
          focusPoint(ag.cursor.x, ag.cursor.y);
          showToast(`Centered on ${ag.name}`, { color: col });
        }
      });
      dom.agentAvatars.appendChild(btn);
    }

    // 2. Live colored agent cursors on canvas (reconciled for smooth 120ms CSS transition)
    const seen = new Set();
    for (const ag of agents) {
      if (!ag.cursor || !Number.isFinite(ag.cursor.x) || !Number.isFinite(ag.cursor.y)) {
        continue;
      }
      const key = ag.name.toLowerCase();
      seen.add(key);

      let cursorEl = state.cursorDom.get(key);
      if (!cursorEl) {
        cursorEl = document.createElement("div");
        cursorEl.className = "agent-cursor";

        const inner = document.createElement("div");
        inner.className = "agent-cursor-inner";

        const svg = document.createElementNS(SVG_NS, "svg");
        svg.setAttribute("class", "agent-cursor-arrow");
        svg.setAttribute("viewBox", "0 0 18 18");
        svg.setAttribute("width", "18");
        svg.setAttribute("height", "18");
        const path = document.createElementNS(SVG_NS, "path");
        path.setAttribute("d", "M2 1.5 L15.5 8.8 L9.5 10.6 L7.3 16.5 Z");
        path.setAttribute("stroke", "#ffffff");
        path.setAttribute("stroke-width", "1.4");
        path.setAttribute("stroke-linejoin", "round");
        svg.appendChild(path);

        const pill = document.createElement("div");
        pill.className = "agent-cursor-pill";
        const nameSpan = document.createElement("span");
        nameSpan.className = "agent-cursor-name";
        const statusSpan = document.createElement("span");
        statusSpan.className = "agent-cursor-status";
        pill.append(nameSpan, statusSpan);

        inner.append(svg, pill);
        cursorEl.appendChild(inner);
        dom.layerCursors.appendChild(cursorEl);
        state.cursorDom.set(key, cursorEl);
      }

      const col = ag.color || agentColorOf(ag.name);
      cursorEl.style.transform = `translate3d(${ag.cursor.x.toFixed(1)}px, ${ag.cursor.y.toFixed(1)}px, 0)`;
      const arrowPath = cursorEl.querySelector("path");
      const pill = cursorEl.querySelector(".agent-cursor-pill");
      const nameSpan = cursorEl.querySelector(".agent-cursor-name");
      const statusSpan = cursorEl.querySelector(".agent-cursor-status");
      if (arrowPath) arrowPath.setAttribute("fill", col);
      if (pill) pill.style.backgroundColor = col;
      if (nameSpan) nameSpan.textContent = ag.name;
      if (statusSpan) {
        const st = STATUS_LABELS[ag.status] || ag.status || "";
        statusSpan.textContent = st && st !== "idle" ? `· ${st}` : "";
      }
    }

    for (const [key, node] of state.cursorDom.entries()) {
      if (!seen.has(key)) {
        node.remove();
        state.cursorDom.delete(key);
      }
    }
  }

  // =========================================================================
  // Selection Sync to Server
  // =========================================================================

  function syncSelectionToServer() {
    const payload = {
      cardIds: Array.from(state.selectedIds),
    };
    if (state.edit.cardId) {
      payload.activeArtboardId = state.edit.cardId;
      if (!payload.cardIds.includes(state.edit.cardId)) {
        payload.cardIds = [state.edit.cardId];
      }
      if (state.edit.selectedEl && state.edit.inspect) {
        const card = getCard(state.edit.cardId);
        if (card) {
          payload.element = buildElementPin(card, state.edit.inspect, state.edit.selectedEl);
        }
      }
    }
    apiPost("selection.set", payload).catch(() => {});
  }

  function selectOnly(cardId, sync = true) {
    state.selectedIds.clear();
    if (cardId) state.selectedIds.add(cardId);
    updateCardsSelectionAndModeClasses();
    renderEdges();
    if (sync) syncSelectionToServer();
  }

  function toggleSelect(cardId) {
    if (state.selectedIds.has(cardId)) {
      state.selectedIds.delete(cardId);
    } else {
      state.selectedIds.add(cardId);
    }
    updateCardsSelectionAndModeClasses();
    renderEdges();
    syncSelectionToServer();
  }

  // =========================================================================
  // Artboard Edit Mode & Right Floating Inspector
  // =========================================================================

  async function enterArtboardEdit(cardId) {
    const card = getCard(cardId);
    if (!card || card.kind !== "artboard") return;

    state.edit = {
      cardId,
      inspect: null,
      hoverEl: null,
      selectedEl: null,
      overflowOpen: false,
      netFailOpen: false,
      busy: true,
    };
    state.selectedIds.clear();
    state.selectedIds.add(cardId);

    dom.modePill.textContent = "Edit Artboard · Esc";
    dom.modePill.classList.add("is-edit");
    dom.inspector.classList.remove("is-hidden");

    updateCardsSelectionAndModeClasses();
    renderInspector();
    renderEditOverlay();
    syncSelectionToServer();

    // Frame artboard nicely if zoomed far out or partially offscreen
    const rect = dom.viewport.getBoundingClientRect();
    const screenW = card.w * state.camera.z;
    const screenX = card.x * state.camera.z + state.camera.x;
    const screenY = card.y * state.camera.z + state.camera.y;
    if (
      screenW < 260 ||
      screenX + screenW < 80 ||
      screenX > rect.width - 80 ||
      screenY > rect.height - 80
    ) {
      focusCard(cardId, { accountForInspector: true });
    }

    await refreshActiveInspect(null);
  }

  function exitArtboardEdit(opts = {}) {
    if (!state.edit.cardId) return;
    state.edit = {
      cardId: null,
      inspect: null,
      hoverEl: null,
      selectedEl: null,
      overflowOpen: false,
      netFailOpen: false,
      busy: false,
    };
    dom.modePill.textContent = "Board";
    dom.modePill.classList.remove("is-edit");
    dom.inspector.classList.add("is-hidden");
    dom.layerEdit.textContent = "";
    updateCardsSelectionAndModeClasses();
    renderEdges();
    if (!opts.silent) {
      syncSelectionToServer();
    }
  }

  async function refreshActiveInspect(keepSelector) {
    const cardId = state.edit.cardId;
    if (!cardId) return;
    state.edit.busy = true;
    try {
      const data = await apiPost("artboard.inspect", { cardId, limit: 400, styles: true });
      if (state.edit.cardId !== cardId) return;
      state.edit.inspect = data;
      if (keepSelector && Array.isArray(data.elements)) {
        state.edit.selectedEl =
          data.elements.find((el) => el.selector === keepSelector) || null;
      } else if (state.edit.selectedEl && Array.isArray(data.elements)) {
        const sel = state.edit.selectedEl.selector;
        state.edit.selectedEl = data.elements.find((el) => el.selector === sel) || null;
      }
      state.edit.hoverEl = null;
      renderInspector();
      renderEditOverlay();
    } catch (err) {
      if (state.edit.cardId === cardId) {
        showToast(err.message || "Failed to inspect artboard", { color: "var(--danger)" });
      }
    } finally {
      if (state.edit.cardId === cardId) {
        state.edit.busy = false;
      }
    }
  }

  function artboardRectToWorldBox(card, viewport, elRect) {
    const vw = Math.max((viewport && viewport[0]) || (card.viewport && card.viewport[0]) || 1920, 1);
    const vh = Math.max((viewport && viewport[1]) || (card.viewport && card.viewport[1]) || 1080, 1);
    const sx = card.w / vw;
    const sy = card.h / vh;
    return {
      x: card.x + elRect.x * sx,
      y: card.y + elRect.y * sy,
      w: elRect.w * sx,
      h: elRect.h * sy,
    };
  }

  function hitTestActiveArtboard(clientX, clientY) {
    const cardId = state.edit.cardId;
    const inspect = state.edit.inspect;
    if (!cardId || !inspect || !Array.isArray(inspect.elements)) return null;
    const card = getCard(cardId);
    if (!card) return null;

    const world = screenToWorld(clientX, clientY);
    if (
      world.x < card.x ||
      world.x > card.x + card.w ||
      world.y < card.y ||
      world.y > card.y + card.h
    ) {
      return null;
    }

    const vp = inspect.viewport || card.viewport || [1920, 1080];
    const ax = ((world.x - card.x) / Math.max(card.w, 1)) * (vp[0] || 1920);
    const ay = ((world.y - card.y) / Math.max(card.h, 1)) * (vp[1] || 1080);

    let best = null;
    let bestArea = Infinity;
    let bestIdx = -1;
    let fallback = null;

    for (let i = 0; i < inspect.elements.length; i += 1) {
      const el = inspect.elements[i];
      const r = el.rect;
      if (!r || r.w <= 0 || r.h <= 0) continue;
      if (ax < r.x || ax > r.x + r.w || ay < r.y || ay > r.y + r.h) continue;
      const isRoot = el.tag === "html" || el.tag === "body";
      if (isRoot) {
        fallback = el;
        continue;
      }
      const area = r.w * r.h;
      if (area < bestArea - 0.5 || (Math.abs(area - bestArea) <= 0.5 && i > bestIdx)) {
        best = el;
        bestArea = area;
        bestIdx = i;
      }
    }
    return best || fallback;
  }

  function renderEditOverlay() {
    dom.layerEdit.textContent = "";
    const cardId = state.edit.cardId;
    if (!cardId) return;
    const card = getCard(cardId);
    if (!card) return;
    const vp = (state.edit.inspect && state.edit.inspect.viewport) || card.viewport || [1920, 1080];

    // Hover outline + badge
    const hov = state.edit.hoverEl;
    if (hov && hov.rect && (!state.edit.selectedEl || hov.selector !== state.edit.selectedEl.selector)) {
      const box = artboardRectToWorldBox(card, vp, hov.rect);
      const div = document.createElement("div");
      div.className = "edit-box edit-box-hover";
      div.style.transform = `translate3d(${box.x}px, ${box.y}px, 0)`;
      div.style.width = `${Math.max(box.w, 2)}px`;
      div.style.height = `${Math.max(box.h, 2)}px`;

      const badge = document.createElement("div");
      badge.className = "edit-badge edit-badge-hover";
      badge.textContent = `${formatElShort(hov)} · ${Math.round(hov.rect.w)}×${Math.round(hov.rect.h)}`;
      div.appendChild(badge);
      dom.layerEdit.appendChild(div);
    }

    // Selected element outline + badge
    const sel = state.edit.selectedEl;
    if (sel && sel.rect) {
      const box = artboardRectToWorldBox(card, vp, sel.rect);
      const div = document.createElement("div");
      div.className = "edit-box edit-box-selected";
      div.style.transform = `translate3d(${box.x}px, ${box.y}px, 0)`;
      div.style.width = `${Math.max(box.w, 2)}px`;
      div.style.height = `${Math.max(box.h, 2)}px`;

      const badge = document.createElement("div");
      badge.className = "edit-badge edit-badge-selected";
      badge.textContent = `${formatElShort(sel)}${sel.line ? ` · L${sel.line}` : ""}`;
      div.appendChild(badge);
      dom.layerEdit.appendChild(div);
    }

    // ElementPin markers for notes pinned to this artboard
    for (const c of state.cards) {
      if (!c.pin || c.pin.artboardId !== cardId) continue;
      const pt = pinWorldPoint(c.pin);
      if (!pt) continue;
      const dot = document.createElement("button");
      dot.type = "button";
      dot.className = "pin-dot";
      dot.style.left = `${pt.x}px`;
      dot.style.top = `${pt.y}px`;
      dot.title = c.text || `Pinned note (${c.pin.selector})`;
      dot.addEventListener("pointerdown", (e) => e.stopPropagation());
      dot.addEventListener("click", (e) => {
        e.stopPropagation();
        exitArtboardEdit({ silent: true });
        selectOnly(c.id, true);
        focusCard(c.id);
      });
      dom.layerEdit.appendChild(dot);
    }
  }

  function renderInspector() {
    const cardId = state.edit.cardId;
    if (!cardId) {
      dom.inspector.classList.add("is-hidden");
      return;
    }
    const card = getCard(cardId);
    if (!card) return;

    dom.inspector.classList.remove("is-hidden");
    dom.inspCardTitle.textContent = cardLabel(card);
    if (card.code) {
      dom.inspCardCode.textContent = card.code;
      dom.inspCardCode.classList.remove("is-hidden");
    } else {
      dom.inspCardCode.classList.add("is-hidden");
    }

    // Diagnostics (overflows & netFailures)
    const inspect = state.edit.inspect;
    const overflows = (inspect && Array.isArray(inspect.overflows) && inspect.overflows) || [];
    const netFailures = (inspect && Array.isArray(inspect.netFailures) && inspect.netFailures) || [];
    const hasDiag = overflows.length > 0 || netFailures.length > 0;
    dom.inspDiagnostics.classList.toggle("is-hidden", !hasDiag);

    if (overflows.length > 0) {
      dom.btnDiagOverflows.textContent =
        overflows.length === 1 ? "1 overflow" : `${overflows.length} overflows`;
      dom.btnDiagOverflows.classList.remove("is-hidden");
      dom.btnDiagOverflows.setAttribute("aria-expanded", String(state.edit.overflowOpen));
      dom.diagOverflowsList.classList.toggle("is-hidden", !state.edit.overflowOpen);
      dom.diagOverflowsList.textContent = "";
      if (state.edit.overflowOpen) {
        for (const ov of overflows) {
          const item = document.createElement("button");
          item.type = "button";
          item.className = "diag-item diag-item-btn";
          const title = document.createElement("div");
          title.className = "diag-item-title";
          title.textContent = `${ov.selector || ov.tag}${ov.line ? ` · L${ov.line}` : ""}`;
          const sub = document.createElement("div");
          sub.className = "diag-item-sub";
          const maxPx = Array.isArray(ov.overflowPx)
            ? Math.round(Math.max(...ov.overflowPx))
            : 0;
          const edges = Array.isArray(ov.edges) ? ov.edges.join(", ") : "";
          sub.textContent = `${ov.kind || "overflow"} (${edges}${maxPx ? ` +${maxPx}px` : ""})`;
          item.append(title, sub);
          item.addEventListener("click", () => {
            if (inspect && Array.isArray(inspect.elements)) {
              const found = inspect.elements.find((e) => e.selector === ov.selector);
              if (found) {
                state.edit.selectedEl = found;
                renderEditOverlay();
                renderInspector();
                syncSelectionToServer();
              }
            }
          });
          dom.diagOverflowsList.appendChild(item);
        }
      }
    } else {
      dom.btnDiagOverflows.classList.add("is-hidden");
      dom.diagOverflowsList.classList.add("is-hidden");
    }

    if (netFailures.length > 0) {
      dom.btnDiagNet.textContent =
        netFailures.length === 1 ? "1 missing asset" : `${netFailures.length} missing assets`;
      dom.btnDiagNet.classList.remove("is-hidden");
      dom.btnDiagNet.setAttribute("aria-expanded", String(state.edit.netFailOpen));
      dom.diagNetList.classList.toggle("is-hidden", !state.edit.netFailOpen);
      dom.diagNetList.textContent = "";
      if (state.edit.netFailOpen) {
        for (const nf of netFailures) {
          const item = document.createElement("div");
          item.className = "diag-item";
          const title = document.createElement("div");
          title.className = "diag-item-title";
          title.textContent = nf.url || "(unknown asset)";
          const sub = document.createElement("div");
          sub.className = "diag-item-sub";
          sub.textContent = nf.reason || "Failed to load";
          item.append(title, sub);
          dom.diagNetList.appendChild(item);
        }
      }
    } else {
      dom.btnDiagNet.classList.add("is-hidden");
      dom.diagNetList.classList.add("is-hidden");
    }

    // Selected Element Body vs Empty Prompt
    const el = state.edit.selectedEl;
    if (!el) {
      dom.inspEmpty.classList.remove("is-hidden");
      dom.inspBody.classList.add("is-hidden");
      return;
    }

    dom.inspEmpty.classList.add("is-hidden");
    dom.inspBody.classList.remove("is-hidden");

    dom.inspTag.textContent = el.tag || "el";
    dom.inspLabel.textContent = el.idAttr
      ? `#${el.idAttr}`
      : el.classes && el.classes.length
        ? `.${el.classes.join(".")}`
        : el.text
          ? el.text.slice(0, 32)
          : "";
    dom.inspSelector.textContent = el.selector || "";
    const fileLabel = basename((inspect && inspect.file) || card.htmlPath || "");
    dom.inspSource.textContent = fileLabel
      ? `${fileLabel}${el.line ? `:${el.line}` : ""}`
      : el.line
        ? `Line ${el.line}`
        : "";

    const r = el.rect || { x: 0, y: 0, w: 0, h: 0 };
    dom.inspX.textContent = String(Math.round(r.x));
    dom.inspY.textContent = String(Math.round(r.y));
    dom.inspW.textContent = String(Math.round(r.w));
    dom.inspH.textContent = String(Math.round(r.h));

    const styles = el.styles || {};
    dom.inspFontSize.textContent = styles["font-size"] || "—";
    dom.inspPadding.textContent = styles.padding || "—";

    const fg = styles.color || "";
    dom.inspColor.textContent = fg || "—";
    const safeFg = safeCssColor(fg);
    dom.inspColorSwatch.classList.toggle("is-hidden", !safeFg);
    if (safeFg) dom.inspColorSwatch.style.backgroundColor = safeFg;

    const bg = styles["background-color"] || "";
    dom.inspBg.textContent = bg || "—";
    const safeBg = safeCssColor(bg);
    dom.inspBgSwatch.classList.toggle("is-hidden", !safeBg);
    if (safeBg) dom.inspBgSwatch.style.backgroundColor = safeBg;

    dom.btnInspEditText.disabled = !el.editableText && !el.text;
  }

  async function patchSelectedElement(patchFields, successToast) {
    const cardId = state.edit.cardId;
    const el = state.edit.selectedEl;
    const inspect = state.edit.inspect;
    if (!cardId || !el) return;

    const body = Object.assign(
      {
        cardId,
        selector: el.selector,
      },
      patchFields
    );
    if (inspect && inspect.revision) {
      body.revision = inspect.revision;
    }

    try {
      const out = await apiPost("artboard.patch", body);
      const card = getCard(cardId);
      if (card && out.revision) {
        card.revision = out.revision;
        const node = state.cardDom.get(cardId);
        if (node) {
          const img = node.querySelector(".artboard-img");
          const frame = node.querySelector(".artboard-frame");
          if (img && frame) updateArtboardImage(img, frame, card, true);
        }
      }
      if (out.warning) {
        showToast(out.warning, { color: "var(--warn)" });
      } else if (successToast) {
        showToast(successToast);
      }
      await refreshActiveInspect(patchFields.visible === false ? null : el.selector);
    } catch (err) {
      showToast(err.message || "Patch failed", { color: "var(--danger)" });
    }
  }

  async function adjustSelectedFontSize(deltaPx) {
    const el = state.edit.selectedEl;
    if (!el) return;
    const raw = (el.styles && el.styles["font-size"]) || "16px";
    const parsed = parseFloat(raw);
    const current = Number.isFinite(parsed) && parsed > 0 ? parsed : 16;
    const next = Math.max(8, Math.round(current + deltaPx));
    await patchSelectedElement(
      { style: { "font-size": `${next}px` } },
      `Font size ${next}px`
    );
  }

  async function duplicateActiveArtboard() {
    const cardId = state.edit.cardId;
    if (!cardId) return;
    try {
      const res = await apiPost("artboard.duplicate", { cardId });
      showToast("Duplicated artboard");
      const newId = (res.card && res.card.id) || res.id || null;
      if (newId) {
        setTimeout(() => {
          if (getCard(newId)) focusCard(newId);
        }, 200);
      }
    } catch (err) {
      showToast(err.message || "Duplicate failed", { color: "var(--danger)" });
    }
  }

  // =========================================================================
  // Modals (New Project, New Slide, Text/Note/Pin Editor)
  // =========================================================================

  function openModal(type, config = {}) {
    state.modal = Object.assign({ type }, config);
    dom.modalBackdrop.classList.remove("is-hidden");
    dom.modalProject.classList.toggle("is-hidden", type !== "project");
    dom.modalSlide.classList.toggle("is-hidden", type !== "slide");
    dom.modalText.classList.toggle("is-hidden", type !== "text");
    if (dom.modalPdf) dom.modalPdf.classList.toggle("is-hidden", type !== "pdf");

    if (type === "project") {
      dom.inputProjectName.value = "";
      dom.errorProject.classList.add("is-hidden");
      setTimeout(() => dom.inputProjectName.focus(), 20);
    } else if (type === "slide") {
      dom.inputSlideTitle.value = "";
      dom.inputSlidePath.value = "";
      dom.errorSlide.classList.add("is-hidden");
      setTimeout(() => dom.inputSlideTitle.focus(), 20);
    } else if (type === "pdf") {
      dom.errorPdf.classList.add("is-hidden");
      dom.pdfExportStatus.classList.add("is-hidden");
      dom.btnPdfSubmit.disabled = false;
      dom.btnPdfSubmit.textContent = "Export PDF";
      const artboards = (state.cards || []).filter((c) => c.kind === "artboard");
      const selArtboards = state.edit.cardId
        ? [getCard(state.edit.cardId)].filter((c) => c && c.kind === "artboard")
        : Array.from(state.selectedIds)
            .map((id) => getCard(id))
            .filter((c) => c && c.kind === "artboard");
      if (artboards.length > 1 && selArtboards.length >= 1 && selArtboards.length < artboards.length) {
        dom.pdfScopeField.classList.remove("is-hidden");
        dom.inputPdfScope.options[0].textContent = `All artboards (${artboards.length})`;
        dom.inputPdfScope.options[1].textContent =
          selArtboards.length === 1
            ? `Selected artboard (${selArtboards[0].code || selArtboards[0].title || "1"})`
            : `Selected artboards (${selArtboards.length})`;
        dom.inputPdfScope.value = "all";
        state.modal.selectedArtboardIds = selArtboards.map((c) => c.id);
      } else {
        dom.pdfScopeField.classList.add("is-hidden");
        dom.inputPdfScope.value = "all";
        state.modal.selectedArtboardIds = [];
      }
      setTimeout(() => dom.btnPdfSubmit.focus(), 20);
    } else if (type === "text") {
      dom.modalTextTitle.textContent = config.title || "Edit Text";
      dom.modalTextLabel.textContent = config.label || "Text";
      dom.btnTextSubmit.textContent = config.submitLabel || "Save";
      dom.modalTextHint.textContent =
        config.hint || "Press Enter to save, Shift+Enter for newline.";
      if (config.context) {
        dom.modalTextContext.textContent = config.context;
        dom.modalTextContext.classList.remove("is-hidden");
      } else {
        dom.modalTextContext.textContent = "";
        dom.modalTextContext.classList.add("is-hidden");
      }
      dom.inputTextValue.value = config.initialValue || "";
      dom.inputTextValue.placeholder = config.placeholder || "Write here...";
      dom.errorText.classList.add("is-hidden");
      setTimeout(() => {
        dom.inputTextValue.focus();
        const len = dom.inputTextValue.value.length;
        if (config.cursorAtEnd) {
          dom.inputTextValue.setSelectionRange(len, len);
        } else {
          dom.inputTextValue.select();
        }
      }, 20);
    }
  }

  function closeModal() {
    state.modal = null;
    dom.modalBackdrop.classList.add("is-hidden");
    dom.modalProject.classList.add("is-hidden");
    dom.modalSlide.classList.add("is-hidden");
    dom.modalText.classList.add("is-hidden");
    if (dom.modalPdf) dom.modalPdf.classList.add("is-hidden");
    focusViewport();
  }

  function formatPdfBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes < 1024) return `${Math.max(0, Math.round(bytes || 0))} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  }

  const PDF_MODE_LABELS = {
    original: "Original",
    lossless: "Lossless",
    share: "Share",
  };

  async function onPdfFormSubmit(e) {
    e.preventDefault();
    const checked = dom.formPdf.querySelector('input[name="pdf-compression"]:checked');
    const compression = checked ? checked.value : "original";
    const scope = dom.inputPdfScope ? dom.inputPdfScope.value : "all";
    const selectedIds =
      scope === "selected" && state.modal && Array.isArray(state.modal.selectedArtboardIds)
        ? state.modal.selectedArtboardIds
        : [];
    const enc = encodeURIComponent(state.project);
    const suffix = compression === "original" ? "" : `-${compression}`;
    const filename =
      selectedIds.length === 1
        ? `${state.project}-slide${suffix}.pdf`
        : `${state.project}-deck${suffix}.pdf`;
    const params = new URLSearchParams({ compression });
    if (selectedIds.length > 0) params.set("cardIds", selectedIds.join(","));
    const url = `/export/${enc}/${encodeURIComponent(filename)}?${params.toString()}`;

    dom.errorPdf.classList.add("is-hidden");
    dom.btnPdfSubmit.disabled = true;
    dom.btnPdfSubmit.textContent = "Exporting…";
    try {
      const res = await fetch(url, { credentials: "same-origin" });
      if (!res.ok) {
        let msg = `Export failed (HTTP ${res.status})`;
        try {
          const data = await res.json();
          if (data && data.error) msg = data.error;
        } catch (_) {}
        throw new Error(msg);
      }
      const blob = await res.blob();
      const pages = Number(res.headers.get("X-Canvas-Pdf-Pages") || "0");
      const sizeText = formatPdfBytes(blob.size);
      const label = PDF_MODE_LABELS[compression] || compression;
      const objUrl = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = objUrl;
      link.download = filename;
      document.body.appendChild(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(objUrl), 5000);

      const pageText = pages > 0 ? `${pages} ${pages === 1 ? "page" : "pages"} · ` : "";
      const summary = `Exported ${filename} (${pageText}${label}, ${sizeText})`;
      dom.pdfExportStatus.textContent = summary;
      dom.pdfExportStatus.classList.remove("is-hidden");
      showToast(summary);
    } catch (err) {
      dom.errorPdf.textContent = err.message || "PDF export failed";
      dom.errorPdf.classList.remove("is-hidden");
      showToast(err.message || "PDF export failed", { color: "var(--danger)" });
    } finally {
      dom.btnPdfSubmit.disabled = false;
      dom.btnPdfSubmit.textContent = "Export PDF";
    }
  }

  function openEditElementTextModal() {
    const el = state.edit.selectedEl;
    if (!el) return;
    openModal("text", {
      mode: "elementText",
      title: "Edit Element Text",
      label: "Element text",
      context: `${el.selector}${el.line ? ` · L${el.line}` : ""}`,
      initialValue: el.text || "",
      submitLabel: "Update Text",
      hint: "Press Enter to patch HTML, Shift+Enter for newline.",
    });
  }

  function openPinAgentModal() {
    const card = getCard(state.edit.cardId);
    const el = state.edit.selectedEl;
    if (!card || !el) return;
    openModal("text", {
      mode: "pinAgent",
      title: "Pin @agent Note",
      label: "Instruction for agent",
      context: `Pinned to ${el.selector} on ${cardLabel(card)}`,
      initialValue: "@agent ",
      placeholder: "@agent make this headline bolder",
      submitLabel: "Pin Note",
      hint: "Press Enter to pin note and notify waiting agents.",
      cursorAtEnd: true,
    });
  }

  function openCreateNoteModal(wx, wy) {
    openModal("text", {
      mode: "createNote",
      title: "New Note",
      label: "Note text (supports @agent mentions)",
      initialValue: "",
      placeholder: "Write a note or @agent instruction...",
      submitLabel: "Add Note",
      x: Math.round(wx),
      y: Math.round(wy),
      cursorAtEnd: true,
    });
  }

  function openEditNoteModal(card) {
    openModal("text", {
      mode: "editNote",
      title: card.kind === "idea" ? "Edit Idea" : "Edit Note",
      label: "Text",
      initialValue: card.text || "",
      submitLabel: "Save",
      cardId: card.id,
      cursorAtEnd: true,
    });
  }

  async function onProjectFormSubmit(e) {
    e.preventDefault();
    const name = dom.inputProjectName.value.trim();
    if (!name || !/^[A-Za-z0-9_-]{1,64}$/.test(name)) {
      dom.errorProject.textContent = "Use 1–64 letters, digits, underscores or hyphens.";
      dom.errorProject.classList.remove("is-hidden");
      return;
    }
    dom.errorProject.classList.add("is-hidden");
    try {
      await apiPost("projects.create", { name }, "");
      closeModal();
      await loadProjects();
      await switchProject(name, { fit: true });
      showToast(`Created project ${name}`);
    } catch (err) {
      dom.errorProject.textContent = err.message || "Could not create project.";
      dom.errorProject.classList.remove("is-hidden");
    }
  }

  async function onSlideFormSubmit(e) {
    e.preventDefault();
    const title = dom.inputSlideTitle.value.trim();
    const rawPath = dom.inputSlidePath.value.trim();
    const vpParts = dom.inputSlideViewport.value.split(",").map((n) => parseInt(n, 10));
    const viewport =
      vpParts.length === 2 && vpParts[0] > 0 && vpParts[1] > 0 ? vpParts : [1920, 1080];

    const body = { viewport };
    if (title) body.title = title;
    if (rawPath) {
      body.path = /\.html?$/i.test(rawPath) ? rawPath : `${rawPath}.html`;
    }

    dom.errorSlide.classList.add("is-hidden");
    try {
      const res = await apiPost("artboard.create", body);
      closeModal();
      showToast(`Created artboard${title ? ` “${title}”` : ""}`);
      const createdId = (res.card && res.card.id) || res.id || null;
      if (createdId) {
        setTimeout(() => {
          if (getCard(createdId)) focusCard(createdId);
        }, 220);
      }
    } catch (err) {
      dom.errorSlide.textContent = err.message || "Could not create artboard.";
      dom.errorSlide.classList.remove("is-hidden");
    }
  }

  async function onTextFormSubmit(e) {
    e.preventDefault();
    if (!state.modal || state.modal.type !== "text") return;
    const mode = state.modal.mode;
    const val = dom.inputTextValue.value;
    const trimmed = val.trim();

    if (mode !== "elementText" && !trimmed) {
      dom.errorText.textContent = "Please enter some text.";
      dom.errorText.classList.remove("is-hidden");
      return;
    }

    dom.errorText.classList.add("is-hidden");
    try {
      if (mode === "elementText") {
        closeModal();
        await patchSelectedElement({ text: val }, "Updated text");
      } else if (mode === "pinAgent") {
        const card = getCard(state.edit.cardId);
        const el = state.edit.selectedEl;
        if (!card || !el) {
          closeModal();
          return;
        }
        const pin = buildElementPin(card, state.edit.inspect, el);
        await apiPost("card.add", {
          kind: "note",
          text: trimmed,
          after: card.id,
          pin,
        });
        closeModal();
        showToast("Pinned @agent note");
      } else if (mode === "createNote") {
        const { x, y } = state.modal;
        await apiPost("card.add", {
          kind: "note",
          text: trimmed,
          x,
          y,
        });
        closeModal();
        setTool("select");
        showToast("Added note");
      } else if (mode === "editNote") {
        const cardId = state.modal.cardId;
        await apiPost("card.update", {
          id: cardId,
          text: trimmed,
        });
        closeModal();
        showToast("Saved note");
      }
    } catch (err) {
      dom.errorText.textContent = err.message || "Operation failed.";
      dom.errorText.classList.remove("is-hidden");
    }
  }

  // =========================================================================
  // Tools & Actions
  // =========================================================================

  function setTool(tool) {
    state.tool = tool;
    for (const btn of dom.toolButtons) {
      btn.classList.toggle("is-active", btn.dataset.tool === tool);
    }
    updateViewportCursor();
  }

  function updateViewportCursor() {
    dom.viewport.classList.remove("cursor-grab", "cursor-grabbing", "cursor-crosshair");
    if (state.gesture && state.gesture.type === "pan") {
      dom.viewport.classList.add("cursor-grabbing");
    } else if (state.spaceDown || state.tool === "hand") {
      dom.viewport.classList.add("cursor-grab");
    } else if (state.tool === "note") {
      dom.viewport.classList.add("cursor-crosshair");
    }
  }

  async function deleteSelectedCards() {
    if (state.edit.cardId || state.selectedIds.size === 0) return;
    const selectedCards = [];
    for (const id of state.selectedIds) {
      if (state.deletingIds.has(id)) continue;
      const card = getCard(id);
      if (card) {
        selectedCards.push(card);
      }
    }
    if (!selectedCards.length) return;

    const project = state.project;
    const ids = selectedCards.map((c) => c.id);
    for (const id of ids) state.deletingIds.add(id);

    try {
      const res = await apiPost("card.delete", { ids });
      if (state.project !== project) return;
      const goneList = Array.isArray(res.ids) && res.ids.length ? res.ids : ids;
      const goneIds = new Set(goneList);
      const deletedCards =
        Array.isArray(res.cards) && res.cards.length ? res.cards : selectedCards;
      const deletedEdges = Array.isArray(res.edges) ? res.edges : [];

      state.cards = state.cards.filter((c) => !goneIds.has(c.id));
      state.edges = state.edges.filter(
        (edge) => !goneIds.has(edge.from) && !goneIds.has(edge.to)
      );
      for (const id of goneIds) {
        state.selectedIds.delete(id);
      }
      if (state.toastCardId && goneIds.has(state.toastCardId)) {
        state.toastCardId = null;
      }
      if (state.lastTap.cardId && goneIds.has(state.lastTap.cardId)) {
        state.lastTap.cardId = null;
      }

      if (deletedCards.length > 0) {
        state.deleteUndoStack.push({ cards: deletedCards, edges: deletedEdges });
        if (state.deleteUndoStack.length > 20) {
          state.deleteUndoStack.shift();
        }
      }

      renderBoard();
      syncSelectionToServer();

      const artboards = deletedCards.filter((c) => c.kind === "artboard");
      const nonArtboards = deletedCards.filter((c) => c.kind !== "artboard");
      let toastMsg;
      if (artboards.length > 0 && nonArtboards.length === 0) {
        toastMsg =
          artboards.length === 1
            ? `Removed ${cardLabel(artboards[0])} from board (HTML kept)`
            : `Removed ${artboards.length} artboards from board (files kept)`;
      } else if (artboards.length > 0 && nonArtboards.length > 0) {
        toastMsg = `Removed ${deletedCards.length} cards from board (HTML kept)`;
      } else {
        toastMsg =
          deletedCards.length === 1 ? "Deleted card" : `Deleted ${deletedCards.length} cards`;
      }
      showToast(toastMsg);
    } catch (err) {
      showToast(err.message || "Delete failed", { color: "var(--danger)" });
    } finally {
      for (const id of ids) state.deletingIds.delete(id);
    }
  }

  async function undoLastDelete() {
    if (state.edit.cardId || state.deleteUndoStack.length === 0) return;
    const project = state.project;
    const entry = state.deleteUndoStack.pop();
    if (!entry || !Array.isArray(entry.cards) || entry.cards.length === 0) return;

    try {
      const res = await apiPost("board.restore", {
        cards: entry.cards,
        edges: entry.edges || [],
      });
      if (state.project !== project) return;
      const restoredCards =
        Array.isArray(res.cards) && res.cards.length ? res.cards : entry.cards;
      const restoredEdges = Array.isArray(res.edges) ? res.edges : [];

      const existingCardIds = new Set(state.cards.map((c) => c.id));
      for (const card of restoredCards) {
        if (!existingCardIds.has(card.id)) {
          state.cards.push(card);
          existingCardIds.add(card.id);
        }
      }
      const existingEdgeIds = new Set(state.edges.map((edge) => edge.id));
      for (const edge of restoredEdges) {
        if (!existingEdgeIds.has(edge.id)) {
          state.edges.push(edge);
          existingEdgeIds.add(edge.id);
        }
      }

      state.selectedIds.clear();
      for (const card of restoredCards) {
        state.selectedIds.add(card.id);
      }
      renderBoard();
      syncSelectionToServer();

      showToast(
        restoredCards.length === 1
          ? `Restored ${cardLabel(restoredCards[0])}`
          : `Restored ${restoredCards.length} cards`
      );
    } catch (err) {
      if (state.project === project) {
        state.deleteUndoStack.push(entry);
      }
      showToast(err.message || "Undo failed", { color: "var(--danger)" });
    }
  }

  // =========================================================================
  // Unified Pointer, Wheel, Pinch & Keyboard Handlers
  // =========================================================================

  function pinchMetrics() {
    const pts = Array.from(state.activePointers.values());
    if (pts.length < 2) return null;
    const [a, b] = pts;
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    return {
      dist: Math.hypot(dx, dy) || 1,
      midX: (a.x + b.x) * 0.5,
      midY: (a.y + b.y) * 0.5,
    };
  }

  function onViewportPointerDown(e) {
    if (e.button === 2) return; // Ignore right-click
    cancelCameraAnim();

    state.activePointers.set(e.pointerId, {
      x: e.clientX,
      y: e.clientY,
      pointerType: e.pointerType,
    });
    try {
      dom.viewport.setPointerCapture(e.pointerId);
    } catch (_) {
      // ignore if capture unavailable
    }

    // Two-finger pinch zoom & pan (iPad / iPhone / touch)
    if (state.activePointers.size === 2) {
      const m = pinchMetrics();
      if (m) {
        // Revert any in-progress single-finger card drag visually
        if (state.gesture && state.gesture.type === "cardDrag") {
          state.gesture = null;
          renderBoard();
        }
        state.gesture = {
          type: "pinch",
          lastDist: m.dist,
          lastMidX: m.midX,
          lastMidY: m.midY,
        };
      }
      return;
    }

    if (state.activePointers.size > 2) return;

    // Focus viewport and clear stale HUD focus so keyboard shortcuts work cleanly
    focusViewport();

    const cardEl = e.target && e.target.closest ? e.target.closest(".card") : null;
    const cardId = cardEl ? cardEl.dataset.cardId : null;
    const card = cardId ? getCard(cardId) : null;
    const isTouch = e.pointerType === "touch";

    // Middle-mouse drag, Space+drag, or Hand tool -> Pan
    if (e.button === 1 || state.spaceDown || state.tool === "hand") {
      state.gesture = {
        type: "pan",
        startX: e.clientX,
        startY: e.clientY,
        camStartX: state.camera.x,
        camStartY: state.camera.y,
        moved: false,
      };
      updateViewportCursor();
      return;
    }

    // Note placement tool
    if (state.tool === "note" && !state.edit.cardId) {
      state.gesture = {
        type: "noteTap",
        startX: e.clientX,
        startY: e.clientY,
        camStartX: state.camera.x,
        camStartY: state.camera.y,
        moved: false,
      };
      return;
    }

    // Artboard Edit Mode
    if (state.edit.cardId) {
      state.gesture = {
        type: "editTap",
        startX: e.clientX,
        startY: e.clientY,
        camStartX: state.camera.x,
        camStartY: state.camera.y,
        onActiveArtboard: cardId === state.edit.cardId,
        isTouch,
        moved: false,
      };
      return;
    }

    // Select Tool
    if (card) {
      // Touch: 1-finger drag moves card ONLY if it is already selected; otherwise pans canvas (tap selects)
      if (isTouch && !state.selectedIds.has(card.id)) {
        state.gesture = {
          type: "panOrSelect",
          cardId: card.id,
          startX: e.clientX,
          startY: e.clientY,
          camStartX: state.camera.x,
          camStartY: state.camera.y,
          moved: false,
        };
        return;
      }

      if (!isTouch) {
        if (e.shiftKey) {
          toggleSelect(card.id);
        } else if (!state.selectedIds.has(card.id)) {
          selectOnly(card.id, true);
        }
      }

      state.gesture = {
        type: "cardDrag",
        cardId: card.id,
        startX: e.clientX,
        startY: e.clientY,
        origX: card.x,
        origY: card.y,
        curX: card.x,
        curY: card.y,
        isTouch,
        moved: false,
        raf: 0,
      };
      return;
    }

    // Empty canvas drag pans; short click clears selection
    state.gesture = {
      type: "panOrClear",
      startX: e.clientX,
      startY: e.clientY,
      camStartX: state.camera.x,
      camStartY: state.camera.y,
      moved: false,
    };
  }

  function onViewportPointerMove(e) {
    const tracked = state.activePointers.get(e.pointerId);
    if (tracked) {
      tracked.x = e.clientX;
      tracked.y = e.clientY;
    }

    // Pinch gesture
    if (state.gesture && state.gesture.type === "pinch" && state.activePointers.size >= 2) {
      const m = pinchMetrics();
      if (!m) return;
      const rect = dom.viewport.getBoundingClientRect();
      const prevMidX = state.gesture.lastMidX - rect.left;
      const prevMidY = state.gesture.lastMidY - rect.top;
      const curMidX = m.midX - rect.left;
      const curMidY = m.midY - rect.top;

      const scaleFactor = m.dist / state.gesture.lastDist;
      const oldZ = state.camera.z;
      const newZ = clamp(oldZ * scaleFactor, MIN_ZOOM, MAX_ZOOM);
      const ratio = newZ / oldZ;

      const worldAtPrevX = (prevMidX - state.camera.x) / oldZ;
      const worldAtPrevY = (prevMidY - state.camera.y) / oldZ;

      state.camera.z = newZ;
      state.camera.x = curMidX - worldAtPrevX * newZ;
      state.camera.y = curMidY - worldAtPrevY * newZ;

      state.gesture.lastDist = m.dist;
      state.gesture.lastMidX = m.midX;
      state.gesture.lastMidY = m.midY;
      if (ratio !== 1 || curMidX !== prevMidX || curMidY !== prevMidY) {
        applyCamera();
      }
      return;
    }

    if (state.gesture) {
      const g = state.gesture;
      const dx = e.clientX - g.startX;
      const dy = e.clientY - g.startY;
      const dist = Math.hypot(dx, dy);
      const threshold = g.isTouch ? 6 : 4;

      if (
        g.type === "pan" ||
        g.type === "panOrClear" ||
        g.type === "panOrSelect" ||
        g.type === "noteTap" ||
        g.type === "editTap"
      ) {
        if (dist > threshold) {
          g.moved = true;
          state.camera.x = g.camStartX + dx;
          state.camera.y = g.camStartY + dy;
          applyCamera();
        }
        return;
      }

      if (g.type === "cardDrag") {
        if (!g.moved && dist <= threshold) return;
        g.moved = true;
        g.curX = g.origX + dx / state.camera.z;
        g.curY = g.origY + dy / state.camera.z;
        if (!g.raf) {
          g.raf = requestAnimationFrame(() => {
            g.raf = 0;
            const node = state.cardDom.get(g.cardId);
            if (node) {
              node.style.transform = `translate3d(${g.curX}px, ${g.curY}px, 0)`;
            }
            renderEdges();
          });
        }
        return;
      }
    }

    // Hover hit-testing in Artboard Edit Mode (desktop mouse/pen)
    if (state.edit.cardId && e.pointerType !== "touch") {
      state.pendingHoverPoint = { x: e.clientX, y: e.clientY };
      if (!state.hoverRaf) {
        state.hoverRaf = requestAnimationFrame(() => {
          state.hoverRaf = 0;
          const pt = state.pendingHoverPoint;
          if (!pt || !state.edit.cardId) return;
          const hit = hitTestActiveArtboard(pt.x, pt.y);
          const prevSel = state.edit.hoverEl && state.edit.hoverEl.selector;
          const nextSel = hit && hit.selector;
          if (prevSel !== nextSel) {
            state.edit.hoverEl = hit;
            renderEditOverlay();
          }
        });
      }
    }
  }

  function handleCardTapOrDoubleTap(cardId, clientX, clientY) {
    const now = performance.now();
    const prev = state.lastTap;
    const isDouble =
      prev.cardId === cardId &&
      now - prev.time < 340 &&
      Math.hypot(clientX - prev.x, clientY - prev.y) < 28;

    if (isDouble) {
      state.lastTap = { time: 0, x: 0, y: 0, cardId: null };
      const card = getCard(cardId);
      if (!card) return;
      if (card.kind === "artboard") {
        enterArtboardEdit(card.id);
      } else if (card.kind === "note" || card.kind === "idea") {
        openEditNoteModal(card);
      }
      return;
    }

    state.lastTap = { time: now, x: clientX, y: clientY, cardId };
  }

  function onViewportPointerUp(e) {
    state.activePointers.delete(e.pointerId);
    try {
      dom.viewport.releasePointerCapture(e.pointerId);
    } catch (_) {
      // ignore
    }

    const g = state.gesture;
    if (!g) return;

    if (g.type === "pinch") {
      if (state.activePointers.size < 2) {
        state.gesture = null;
      }
      return;
    }

    state.gesture = null;
    updateViewportCursor();

    if (g.type === "cardDrag") {
      if (g.raf) cancelAnimationFrame(g.raf);
      if (g.moved) {
        const card = getCard(g.cardId);
        const nx = Math.round(g.curX);
        const ny = Math.round(g.curY);
        if (card) {
          card.x = nx;
          card.y = ny;
          renderBoard();
        }
        saveCardLayout(g.cardId, { x: nx, y: ny });
      } else {
        handleCardTapOrDoubleTap(g.cardId, e.clientX, e.clientY);
      }
      return;
    }

    if (g.type === "panOrSelect") {
      if (!g.moved) {
        selectOnly(g.cardId, true);
        handleCardTapOrDoubleTap(g.cardId, e.clientX, e.clientY);
      }
      return;
    }

    if (g.type === "panOrClear") {
      if (!g.moved && state.selectedIds.size > 0) {
        selectOnly(null, true);
      }
      return;
    }

    if (g.type === "noteTap") {
      if (!g.moved) {
        const world = screenToWorld(e.clientX, e.clientY);
        openCreateNoteModal(world.x, world.y);
      }
      return;
    }

    if (g.type === "editTap") {
      if (!g.moved) {
        const hit = hitTestActiveArtboard(e.clientX, e.clientY);
        if (hit) {
          state.edit.selectedEl = hit;
          state.edit.hoverEl = null;
          renderEditOverlay();
          renderInspector();
          syncSelectionToServer();
        } else if (!g.onActiveArtboard) {
          // Clicking outside active artboard clears element selection (or exits if already none)
          if (state.edit.selectedEl) {
            state.edit.selectedEl = null;
            renderEditOverlay();
            renderInspector();
            syncSelectionToServer();
          } else {
            exitArtboardEdit();
          }
        }
      }
    }
  }

  function onViewportWheel(e) {
    e.preventDefault();
    cancelCameraAnim();

    // Ctrl+wheel (and macOS trackpad pinch which emits ctrlKey: true) -> Zoom around cursor
    if (e.ctrlKey || e.metaKey) {
      const intensity = e.deltaMode === 1 ? 0.06 : 0.008;
      const factor = Math.exp(-e.deltaY * intensity);
      zoomAroundScreenPoint(factor, e.clientX, e.clientY);
      return;
    }

    // Standard wheel / trackpad two-finger scroll -> Pan
    const scale = e.deltaMode === 1 ? 24 : 1;
    state.camera.x -= e.deltaX * scale;
    state.camera.y -= e.deltaY * scale;
    applyCamera();
  }

  function onKeyDown(e) {
    if (e.isComposing) return;

    if (e.key === "Escape" || e.code === "Escape") {
      if (state.modal) {
        e.preventDefault();
        closeModal();
        return;
      }
      if (state.edit.cardId) {
        e.preventDefault();
        exitArtboardEdit();
        return;
      }
      if (state.selectedIds.size > 0) {
        e.preventDefault();
        selectOnly(null, true);
        return;
      }
      if (state.tool !== "select") {
        e.preventDefault();
        setTool("select");
      }
      return;
    }

    if (
      state.modal ||
      isEditableTarget(e.target) ||
      isEditableTarget(document.activeElement) ||
      !dom.authScreen.classList.contains("is-hidden")
    ) {
      return;
    }

    const mod = e.metaKey || e.ctrlKey;

    if (mod && e.shiftKey && matchesShortcutKey(e, "l", "KeyL")) {
      e.preventDefault();
      applyTheme(state.theme === "dark" ? "light" : "dark");
      return;
    }

    if (mod && !e.shiftKey && !e.altKey && matchesShortcutKey(e, "z", "KeyZ")) {
      if (!state.edit.cardId && state.deleteUndoStack.length > 0) {
        e.preventDefault();
        if (!e.repeat) undoLastDelete();
      }
      return;
    }

    if (mod && (e.key === "0" || e.code === "Digit0" || e.code === "Numpad0")) {
      e.preventDefault();
      resetZoomTo100();
      return;
    }

    if (mod && (e.key === "=" || e.key === "+" || e.code === "Equal" || e.code === "NumpadAdd")) {
      e.preventDefault();
      const rect = dom.viewport.getBoundingClientRect();
      zoomAroundScreenPoint(1.22, rect.left + rect.width * 0.5, rect.top + rect.height * 0.5);
      return;
    }

    if (mod && (e.key === "-" || e.code === "Minus" || e.code === "NumpadSubtract")) {
      e.preventDefault();
      const rect = dom.viewport.getBoundingClientRect();
      zoomAroundScreenPoint(1 / 1.22, rect.left + rect.width * 0.5, rect.top + rect.height * 0.5);
      return;
    }

    if (e.shiftKey && !mod && !e.altKey && (e.key === "!" || e.code === "Digit1")) {
      e.preventDefault();
      fitAll(true);
      return;
    }

    if (!mod && !e.altKey) {
      if (matchesShortcutKey(e, "v", "KeyV")) {
        e.preventDefault();
        setTool("select");
        return;
      }
      if (matchesShortcutKey(e, "h", "KeyH")) {
        e.preventDefault();
        setTool("hand");
        return;
      }
      if (matchesShortcutKey(e, "n", "KeyN")) {
        e.preventDefault();
        setTool("note");
        return;
      }
      if (e.code === "Space" && !state.spaceDown) {
        e.preventDefault();
        state.spaceDown = true;
        updateViewportCursor();
        return;
      }
      if (
        e.key === "Delete" ||
        e.key === "Backspace" ||
        e.code === "Delete" ||
        e.code === "Backspace"
      ) {
        if (state.edit.cardId) {
          return;
        }
        e.preventDefault();
        if (!e.repeat) {
          deleteSelectedCards();
        }
      }
    }
  }

  function onKeyUp(e) {
    if (e.code === "Space" && state.spaceDown) {
      state.spaceDown = false;
      updateViewportCursor();
    }
  }

  // =========================================================================
  // Event Wiring & Bootstrap
  // =========================================================================

  function bindEvents() {
    // Auth
    dom.authForm.addEventListener("submit", onAuthSubmit);
    dom.btnSignout.addEventListener("click", onSignOut);

    // Top-left HUD
    dom.projectSelect.addEventListener("change", () => {
      const next = dom.projectSelect.value;
      focusViewport();
      if (next && next !== state.project) {
        switchProject(next, { fit: true });
      }
    });
    dom.btnNewProject.addEventListener("click", () => openModal("project"));
    dom.modePill.addEventListener("click", () => {
      if (state.edit.cardId) exitArtboardEdit();
      focusViewport();
    });

    // Top-right HUD
    dom.btnNewSlide.addEventListener("click", () => openModal("slide"));
    dom.btnPdf.addEventListener("click", () => {
      openModal("pdf");
    });
    dom.btnTheme.addEventListener("click", () => {
      applyTheme(state.theme === "dark" ? "light" : "dark");
      focusViewport();
    });

    // Bottom-left Toast
    dom.toast.addEventListener("click", () => {
      if (state.toastCardId && getCard(state.toastCardId)) {
        focusCard(state.toastCardId);
      }
      hideToast();
      focusViewport();
    });

    // Bottom-center Toolbar
    for (const btn of dom.toolButtons) {
      btn.addEventListener("click", () => {
        setTool(btn.dataset.tool);
        focusViewport();
      });
    }

    // Bottom-right Zoom Pill
    dom.btnZoomOut.addEventListener("click", () => {
      const rect = dom.viewport.getBoundingClientRect();
      zoomAroundScreenPoint(1 / 1.25, rect.left + rect.width * 0.5, rect.top + rect.height * 0.5);
      focusViewport();
    });
    dom.btnZoomIn.addEventListener("click", () => {
      const rect = dom.viewport.getBoundingClientRect();
      zoomAroundScreenPoint(1.25, rect.left + rect.width * 0.5, rect.top + rect.height * 0.5);
      focusViewport();
    });
    dom.btnZoomReset.addEventListener("click", () => {
      resetZoomTo100();
      focusViewport();
    });
    dom.btnZoomFit.addEventListener("click", () => {
      fitAll(true);
      focusViewport();
    });

    // Inspector
    dom.btnInspClose.addEventListener("click", () => exitArtboardEdit());
    dom.btnInspDuplicateEmpty.addEventListener("click", duplicateActiveArtboard);
    dom.btnInspDuplicate.addEventListener("click", duplicateActiveArtboard);
    dom.btnInspEditText.addEventListener("click", openEditElementTextModal);
    dom.btnInspFontDec.addEventListener("click", () => adjustSelectedFontSize(-2));
    dom.btnInspFontInc.addEventListener("click", () => adjustSelectedFontSize(2));
    dom.btnInspHide.addEventListener("click", () =>
      patchSelectedElement({ visible: false }, "Hidden element")
    );
    dom.btnInspPin.addEventListener("click", openPinAgentModal);

    dom.inspSelector.addEventListener("click", () => {
      const text = dom.inspSelector.textContent;
      if (!text) return;
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard
          .writeText(text)
          .then(() => showToast("Copied selector"))
          .catch(() => showToast("Copied"));
      }
    });

    dom.btnDiagOverflows.addEventListener("click", () => {
      state.edit.overflowOpen = !state.edit.overflowOpen;
      renderInspector();
    });
    dom.btnDiagNet.addEventListener("click", () => {
      state.edit.netFailOpen = !state.edit.netFailOpen;
      renderInspector();
    });

    // Modals
    dom.modalBackdrop.addEventListener("click", (e) => {
      if (e.target === dom.modalBackdrop) closeModal();
    });
    for (const btn of document.querySelectorAll(".modal-close")) {
      btn.addEventListener("click", closeModal);
    }
    dom.formProject.addEventListener("submit", onProjectFormSubmit);
    dom.formSlide.addEventListener("submit", onSlideFormSubmit);
    dom.formText.addEventListener("submit", onTextFormSubmit);
    if (dom.formPdf) dom.formPdf.addEventListener("submit", onPdfFormSubmit);
    dom.inputTextValue.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        dom.formText.requestSubmit();
      }
    });

    // Canvas Viewport Input
    dom.viewport.addEventListener("pointerdown", onViewportPointerDown);
    dom.viewport.addEventListener("pointermove", onViewportPointerMove);
    dom.viewport.addEventListener("pointerup", onViewportPointerUp);
    dom.viewport.addEventListener("pointercancel", onViewportPointerUp);
    dom.viewport.addEventListener("wheel", onViewportWheel, { passive: false });

    // Keyboard & Window
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", () => {
      state.spaceDown = false;
      state.activePointers.clear();
      updateViewportCursor();
    });
    window.addEventListener("resize", () => applyCamera());

    // Save health
    dom.saveBannerRetry.addEventListener("click", () => {
      if (state.loadError) {
        loadBoard({ fit: !state.hasFittedProject });
      } else {
        retryUnsaved();
      }
    });
    dom.saveBannerCopy.addEventListener("click", copyUnsavedLayout);
    dom.saveBannerDiscard.addEventListener("click", dismissSaveHealth);
    window.addEventListener("beforeunload", (e) => {
      if (state.unsaved.size === 0) return;
      // Positions are kept in localStorage too, but leaving should still be a choice.
      e.preventDefault();
      e.returnValue = "";
    });
  }

  function init() {
    try {
      const savedTheme = localStorage.getItem(STORAGE_THEME);
      if (savedTheme === "light" || savedTheme === "dark") {
        state.theme = savedTheme;
      }
      const savedName = localStorage.getItem(STORAGE_AGENT);
      if (savedName) {
        state.agentName = sanitizeAgentName(savedName);
      }
    } catch (_) {
      // ignore storage errors
    }

    applyTheme(state.theme);
    applyCamera();
    bindEvents();
    checkAuthAndBoot();
  }

  init();
})();
