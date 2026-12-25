"use strict";

const $ = (id) => document.getElementById(id);
const state = {
  session: null,
  timeline: null,
  selected: null,
  evidenceDetail: null,
  mode: "timeline",
  granularity: "hour",
  ocr: null,
  ocrTimer: null,
  tray: null,
  theme: "system",
  toastTimer: null,
  evidenceRequest: null,
  evidenceObjectUrl: null,
  evidenceMediaKey: null,
  queryController: null,
  queryGeneration: 0,
  queryKind: null,
  timelineLayoutObserver: null,
  timelineLayoutFrame: null,
};

const SOURCE_LABEL = {
  activity: "前台活动",
  workspace: "工作区清单",
  screen: "屏幕证据",
  browser: "浏览器",
  editor: "编辑器",
  terminal: "终端",
  office: "办公文档",
  agent: "Agent 会话",
  file: "文件",
  other: "其他",
};

const SOURCE_ICON = {
  activity: "i-clock",
  workspace: "i-window",
  screen: "i-image",
  browser: "i-globe",
  editor: "i-file",
  terminal: "i-terminal",
  office: "i-file",
  agent: "i-bot",
  file: "i-file",
  other: "i-window",
};

const KIND_LABEL = {
  observation: "结构化观测",
  workspace: "工作区清单",
  visual_evidence: "视觉证据",
};

const EVIDENCE_ZOOM_STEPS = [100, 150, 200];
let evidenceZoomPercent = 100;

function esc(value) {
  return String(value ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function icon(name, className = "icon") {
  return `<svg class="${className}" aria-hidden="true"><use href="#${name}"></use></svg>`;
}

const nativeSession = (() => {
  const bridge = window.__THENDOCK_SESSION__;
  const validSecret = (value) => typeof value === "string" && /^[0-9a-f]{64}$/i.test(value);
  if (!bridge || !validSecret(bridge.bearer_token) || !validSecret(bridge.csrf_token)) return null;
  return Object.freeze({ bearer_token: bridge.bearer_token, csrf_token: bridge.csrf_token });
})();

function nativeDesktop() {
  return Boolean(window.__THENDOCK_DESKTOP__ && typeof window.ipc?.postMessage === "function");
}

function sessionHeaders(extra = {}) {
  const headers = { ...extra };
  if (nativeSession) {
    headers.Authorization = `Bearer ${nativeSession.bearer_token}`;
    headers["x-thendock-csrf"] = nativeSession.csrf_token;
  }
  return headers;
}

async function fetchAuthorized(path, options = {}) {
  return fetch(path, { ...options, headers: sessionHeaders(options.headers) });
}

async function api(path, options = {}) {
  const init = { ...options, headers: { ...(options.headers || {}) } };
  if (init.body && typeof init.body !== "string") {
    init.headers["content-type"] = "application/json";
    init.body = JSON.stringify(init.body);
  }
  const response = await fetchAuthorized(path, init);
  if (!response.ok) {
    let message = `请求失败（${response.status}）`;
    try {
      const body = await response.json();
      message = body.error?.message || message;
    } catch (_) {}
    throw new Error(message);
  }
  return response.json();
}

function toast(message, isError = false) {
  const node = $("toast");
  node.textContent = message;
  node.classList.toggle("error", isError);
  node.classList.add("visible");
  clearTimeout(state.toastTimer);
  state.toastTimer = setTimeout(() => node.classList.remove("visible"), 2800);
}

function setQueryLoading(active, kind = null) {
  const indicator = $("timeline-loading");
  const grid = $("timeline-grid");
  indicator.hidden = !active;
  indicator.textContent = kind === "search" ? "正在搜索…" : "正在加载…";
  grid.setAttribute("aria-busy", String(active));
  grid.closest(".timeline-pane")?.classList.toggle("is-loading", active);
}

function beginQuery(kind) {
  if (state.queryController) state.queryController.abort();
  const controller = new AbortController();
  const query = { id: state.queryGeneration + 1, kind, controller };
  state.queryGeneration = query.id;
  state.queryController = controller;
  state.queryKind = kind;
  setQueryLoading(true, kind);
  return query;
}

function isCurrentQuery(query) {
  return query.id === state.queryGeneration && !query.controller.signal.aborted;
}

function finishQuery(query) {
  if (!isCurrentQuery(query)) return false;
  state.queryController = null;
  state.queryKind = null;
  setQueryLoading(false);
  return true;
}

function parseDate(value) {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : date;
}

function localDateValue(value) {
  const date = parseDate(value);
  if (!date) return "";
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${date.getFullYear()}-${month}-${day}`;
}

function sessionDefaultDate() {
  return localDateValue(state.session?.reference_at) || state.session?.default_date || "";
}

function formatTime(value, withDate = false) {
  const date = parseDate(value);
  if (!date) return "未知";
  const options = withDate
    ? { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }
    : { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false };
  return new Intl.DateTimeFormat("zh-CN", options).format(date);
}

function formatDelta(seconds) {
  if (seconds === null || seconds === undefined) return "时间差未知";
  const value = Math.max(0, Number(seconds));
  if (value < 60) return `差 ${value} 秒`;
  if (value < 3600) return `差 ${Math.floor(value / 60)} 分 ${value % 60} 秒`;
  if (value < 86400) return `差 ${Math.floor(value / 3600)} 小时 ${Math.floor((value % 3600) / 60)} 分`;
  return `差 ${Math.floor(value / 86400)} 天 ${Math.floor((value % 86400) / 3600)} 小时`;
}

function normalizeTheme(theme) {
  return ["system", "light", "dark"].includes(theme) ? theme : "system";
}

function applyTheme(theme) {
  const normalized = normalizeTheme(theme);
  state.theme = normalized;
  if (normalized === "system") {
    document.documentElement.removeAttribute("data-theme");
  } else {
    document.documentElement.dataset.theme = normalized;
  }
  document.querySelectorAll("[data-theme-choice]").forEach((button) => {
    button.setAttribute("aria-pressed", String(button.dataset.themeChoice === normalized));
  });
  try {
    localStorage.setItem("thendock-theme", normalized);
  } catch (_) {}
  if (nativeDesktop()) window.ipc.postMessage(`theme:${normalized}`);
}

function initTheme() {
  let saved = "system";
  try {
    saved = localStorage.getItem("thendock-theme") || "system";
  } catch (_) {}
  applyTheme(normalizeTheme(saved));
  window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
    if (state.theme === "system") applyTheme("system");
  });
}

async function setThemePreference(theme) {
  try {
    const result = await api("/api/theme", { method: "POST", body: { theme } });
    applyTheme(result.theme);
  } catch (error) {
    toast(error.message, true);
  }
}

function fillSelect(id, values, defaultLabel, labeler = (value) => value) {
  const select = $(id);
  select.replaceChildren(new Option(defaultLabel, ""));
  values.forEach((value) => select.append(new Option(labeler(value), value)));
}

function applySession(session) {
  state.session = session;
  state.tray = session.tray;
  state.ocr = session.ocr;
  applyTheme(session.theme);
  $("date-filter").value = sessionDefaultDate();
  fillSelect("source-filter", session.sources, "全部来源", (value) => SOURCE_LABEL[value] || value);
  fillSelect("app-filter", session.apps, "全部应用");
  fillSelect("project-filter", session.projects, "全部项目");
  $("stat-observations").textContent = session.stats.observations;
  $("stat-evidence").textContent = session.stats.visual_evidence;
  $("stat-gaps").textContent = session.stats.gaps;
  applyOcr(session.ocr);
  applyTray(session.tray);
}

function isoFromLocalInput(id) {
  const value = $(id).value;
  if (!value) return null;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : date.toISOString();
}

function baseFilterParams() {
  const params = new URLSearchParams();
  const from = isoFromLocalInput("from-filter");
  const to = isoFromLocalInput("to-filter");
  if (from) params.set("from", from);
  if (to) params.set("to", to);
  for (const key of ["source", "app", "project"]) {
    const value = $(`${key}-filter`).value;
    if (value) params.set(key, value);
  }
  return params;
}

function timelineParams() {
  const params = baseFilterParams();
  if (!$("from-filter").value && !$("to-filter").value) {
    params.set("date", $("date-filter").value);
  }
  params.set("granularity", state.granularity);
  params.set("timezone_offset_minutes", String(-new Date().getTimezoneOffset()));
  return params;
}

function resetFilters() {
  $("source-filter").value = "";
  $("app-filter").value = "";
  $("project-filter").value = "";
  $("from-filter").value = "";
  $("to-filter").value = "";
  $("date-filter").value = sessionDefaultDate();
  $("search-input").value = "";
  state.mode = "timeline";
  loadTimeline();
}

const GAP_REASON = {
  paused: "已暂停", locked: "工作站锁定", idle: "离席空闲", privacy_excluded: "隐私排除",
  privacy_uncertain: "隐私状态不明", capture_error: "采集错误", disabled: "模块停用",
  shutdown: "关机", crash: "异常退出", budget: "资源降级", high_load: "高负载",
  battery: "电量保护", gaming: "游戏模式", presentation: "演示模式", unknown: "原因未知",
};

function gapReasonLabel(reason) {
  return typeof reason === "string" && Object.prototype.hasOwnProperty.call(GAP_REASON, reason)
    ? GAP_REASON[reason]
    : GAP_REASON.unknown;
}

function stateLabel(value) {
  return { current: "最新有效", stale: "已过期", invalidated: "已失效", missing: "无观测" }[value] || value;
}

function sourceName(source) {
  return `${SOURCE_LABEL[source.kind] || source.kind} · ${source.adapter}`;
}

function clamp(value, min, max) {
  return Math.min(max, Math.max(min, value));
}

const TIMELINE_EVENT_WIDTH = 154;
const TIMELINE_EVENT_HEIGHT = 64;
const TIMELINE_EVENT_GAP = 8;
const TIMELINE_EVENT_TOP = 16;
const TIMELINE_EVENT_STEP = 74;
const TIMELINE_TRACK_MIN_HEIGHT = 92;

function timelineEventLeft(button, trackWidth) {
  const position = clamp(Number(button.dataset.position || 0), 0, 100);
  const cardWidth = Math.min(TIMELINE_EVENT_WIDTH, Math.max(0, trackWidth - 8));
  const maxLeft = Math.max(0, trackWidth - cardWidth - 8);
  return { position, cardWidth, left: (position / 100) * maxLeft };
}

function layoutTimelineTracks() {
  if (state.mode !== "timeline") return;
  const grid = $("timeline-grid");
  grid.querySelectorAll(".lane-row").forEach((row) => {
    const track = row.querySelector(".lane-track");
    if (!track) return;
    const width = track.clientWidth || 480;
    const events = [...track.querySelectorAll(".timeline-event")].map((button, order) => ({
      button,
      order,
      ...timelineEventLeft(button, width),
    }));
    if (!events.length) {
      track.style.height = `${TIMELINE_TRACK_MIN_HEIGHT}px`;
      row.style.minHeight = `${TIMELINE_TRACK_MIN_HEIGHT}px`;
      return;
    }
    events.sort((left, right) => left.position - right.position || left.order - right.order);
    const rows = [];
    let bottom = TIMELINE_EVENT_TOP;
    events.forEach((event) => {
      const right = event.left + event.cardWidth;
      const slot = rows.findIndex((occupied) => occupied.every((placed) =>
        right + TIMELINE_EVENT_GAP <= placed.left ||
        event.left >= placed.left + placed.width + TIMELINE_EVENT_GAP));
      const rowIndex = slot === -1 ? rows.length : slot;
      if (slot === -1) rows.push([]);
      rows[rowIndex].push({ left: event.left, width: event.cardWidth });
      event.button.style.left = `${event.left}px`;
      event.button.style.right = "auto";
      event.button.style.top = `${TIMELINE_EVENT_TOP + rowIndex * TIMELINE_EVENT_STEP}px`;
      event.button.style.width = `${event.cardWidth}px`;
      bottom = Math.max(bottom, TIMELINE_EVENT_TOP + rowIndex * TIMELINE_EVENT_STEP + TIMELINE_EVENT_HEIGHT);
    });
    const height = Math.max(TIMELINE_TRACK_MIN_HEIGHT, bottom + 12);
    track.style.height = `${height}px`;
    row.style.minHeight = `${height}px`;
    row.style.height = `${height}px`;
  });
}

function scheduleTimelineLayout() {
  if (state.timelineLayoutFrame !== null) cancelAnimationFrame(state.timelineLayoutFrame);
  state.timelineLayoutFrame = requestAnimationFrame(() => {
    state.timelineLayoutFrame = null;
    layoutTimelineTracks();
  });
}

function observeTimelineLayout() {
  if (state.timelineLayoutObserver || typeof ResizeObserver === "undefined") return;
  state.timelineLayoutObserver = new ResizeObserver(scheduleTimelineLayout);
  state.timelineLayoutObserver.observe($("timeline-grid"));
}

function renderTimeline(result) {
  state.timeline = result;
  state.mode = "timeline";
  const summary = `${formatTime(result.from, true)} — ${formatTime(result.to, true)} · 参考 ${formatTime(result.query_at, true)} · ${result.total_items} 条记录 · ${result.gaps.length} 个缺口`;
  $("timeline-summary").textContent = summary;
  const grid = $("timeline-grid");
  grid.replaceChildren();
  if (!result.lanes.length) {
    const empty = document.createElement("div");
    empty.className = "empty-timeline";
    empty.innerHTML = "<strong>此筛选范围内没有观测</strong><span>调整日期、来源、应用或时间范围后重试。</span>";
    grid.append(empty);
    renderGaps(result.gaps);
    return;
  }
  const fromMs = new Date(result.from).getTime();
  const toMs = new Date(result.to).getTime();
  const span = Math.max(1, toMs - fromMs);
  const percent = (value) => clamp(((new Date(value).getTime() - fromMs) / span) * 100, 0, 100);
  const header = document.createElement("div");
  header.className = "timeline-header-row";
  header.style.setProperty("--bucket-count", String(result.buckets.length));
  header.innerHTML = `<div class="corner">来源 / 实际观测</div><div class="bucket-axis">${result.buckets
    .map((bucket) => `<div class="bucket" title="${esc(formatTime(bucket.start, true))}">${esc(bucket.label)}</div>`)
    .join("")}</div>`;
  grid.append(header);

  result.lanes.forEach((lane) => {
    const row = document.createElement("div");
    row.className = "lane-row";
    row.style.setProperty("--bucket-count", String(result.buckets.length));
    const observed = lane.observed_at
      ? `观测 ${formatTime(lane.observed_at)} · ${formatDelta(lane.delta_seconds)}`
      : "无实际观测";
    const meta = document.createElement("div");
    meta.className = "lane-meta";
    meta.innerHTML = `
      <div class="lane-title">${icon(SOURCE_ICON[lane.source_kind] || "i-window")}<strong title="${esc(sourceName(lane.source))}">${esc(sourceName(lane.source))}</strong></div>
      <div class="lane-badges">
        <span class="chip ${esc(lane.state)}" title="${esc(lane.state_reason || "")}">${esc(stateLabel(lane.state))}</span>
        ${lane.gaps.length ? `<span class="chip gap">${lane.gaps.length} 个缺口</span>` : ""}
      </div>
      <div class="lane-time">${esc(observed)}</div>`;
    const track = document.createElement("div");
    track.className = "lane-track";
    track.innerHTML = `<div class="lane-columns">${result.buckets.map(() => "<span></span>").join("")}</div>`;
    lane.gaps.forEach((gap) => {
      const left = percent(gap.start);
      const right = clamp(percent(gap.end), left, 100);
      const band = document.createElement("div");
      band.className = "gap-band";
      band.style.left = `${left}%`;
      band.style.width = `${Math.max(right - left, 1)}%`;
      band.title = `${gapReasonLabel(gap.reason)}: ${formatTime(gap.start)} — ${formatTime(gap.end)}`;
      band.textContent = gapReasonLabel(gap.reason);
      track.append(band);
    });
    lane.items.forEach((item) => {
      const button = document.createElement("button");
      const selected = state.selected?.kind === item.kind && state.selected?.id === item.id;
      button.type = "button";
      button.className = `timeline-event ${item.validity}${selected ? " selected" : ""}`;
      button.dataset.kind = item.kind;
      button.dataset.id = item.id;
      const position = percent(item.observed_at);
      button.dataset.position = String(position);
      button.title = `${item.title || item.object_id}\n${formatTime(item.observed_at, true)} · ${formatDelta(item.delta_seconds)}`;
      const isWorkspace = item.app || item.project || item.kind === "workspace";
      const sub = isWorkspace ? [item.app, item.project].filter(Boolean).join(" · ") || "工作区" : item.object_id;
      button.innerHTML = `<span class="event-top"><span>${esc(formatTime(item.observed_at))}</span><span>${esc(formatDelta(item.delta_seconds))}</span></span><span class="event-title">${esc(item.title || item.object_id)}</span><span class="event-sub">${esc(sub)}</span>`;
      button.addEventListener("click", () => selectItem(item));
      track.append(button);
    });
    row.append(meta, track);
    grid.append(row);
  });
  if (result.missing_sources?.length) {
    const missing = document.createElement("div");
    missing.className = "missing-sources";
    missing.innerHTML = `<span class="chip missing">无观测来源</span>${result.missing_sources
      .map((kind) => `<span class="chip">${esc(SOURCE_LABEL[kind] || kind)}</span>`)
      .join("")}`;
    grid.append(missing);
  }
  renderGaps(result.gaps);
  layoutTimelineTracks();
  document.querySelectorAll(".timeline-event").forEach((button) => {
    if (state.selected && button.dataset.id === state.selected.id && button.dataset.kind === state.selected.kind) {
      button.classList.add("selected");
    }
  });
}

async function loadTimeline() {
  const query = beginQuery("timeline");
  try {
    const result = await api(`/api/timeline?${timelineParams().toString()}`, {
      signal: query.controller.signal,
      cache: "no-store",
    });
    if (!isCurrentQuery(query)) return;
    renderTimeline(result);
  } catch (error) {
    if (query.controller.signal.aborted || error?.name === "AbortError" || !isCurrentQuery(query)) return;
    finishQuery(query);
    toast(error.message, true);
    return;
  }
  finishQuery(query);
}

function searchHitToItem(hit, kind) {
  const queryAt = parseDate(state.session?.reference_at) || new Date();
  if (kind === "visual_evidence") {
    const evidence = hit.evidence;
    const observed = parseDate(evidence.captured_at) || queryAt;
    return {
      id: evidence.id, kind, source: { kind: "screen", adapter: "system" },
      observed_at: evidence.captured_at, recorded_at: evidence.recorded_at,
      delta_seconds: Math.max(0, Math.round((queryAt - observed) / 1000)),
      validity: "valid", validity_reason: null, title: `屏幕证据 · ${evidence.display_id}`,
      object_id: evidence.display_id, uri: null, app: null, project: null,
      capabilities: null, restore: null, version: null, evidence_id: evidence.id,
      display_id: evidence.display_id, mime_type: evidence.mime_type,
      snippet: hit.snippet || "", matched_fields: [hit.matched_field],
    };
  }
  const observation = hit.observation;
  const observed = parseDate(observation.observed_at) || queryAt;
  return {
    id: observation.id, kind: "observation", source: observation.source,
    observed_at: observation.observed_at, recorded_at: observation.recorded_at,
    delta_seconds: Math.max(0, Math.round((queryAt - observed) / 1000)),
    validity: "valid", validity_reason: null, title: observation.title,
    object_id: observation.object_id, uri: observation.uri, app: observation.app,
    project: observation.project, capabilities: observation.capabilities,
    restore: observation.restore, version: observation.version,
    evidence_id: null, display_id: null, mime_type: null,
    snippet: hit.snippet || observation.searchable_text || "", matched_fields: hit.matched_fields || [],
  };
}

function renderSearchResults(result, term) {
  state.mode = "search";
  const grid = $("timeline-grid");
  grid.replaceChildren();
  const hits = [
    ...result.observations.map((hit) => ({ hit, kind: "observation" })),
    ...result.visual_evidence.map((hit) => ({ hit, kind: "visual_evidence" })),
  ];
  $("timeline-summary").textContent = `“${term}” · ${hits.length} 条命中 · 快捷搜索与管理面板共用同一授权范围`;
  if (!hits.length) {
    const empty = document.createElement("div");
    empty.className = "empty-timeline";
    empty.innerHTML = "<strong>没有可重复的命中</strong><span>可尝试文件名、网址、中文短词或带标点的原始报错。</span>";
    grid.append(empty);
    return;
  }
  const list = document.createElement("div");
  list.className = "search-results";
  hits.forEach(({ hit, kind }) => {
    const item = searchHitToItem(hit, kind);
    const button = document.createElement("button");
    button.type = "button";
    button.className = "search-hit";
    button.dataset.kind = item.kind;
    button.dataset.id = item.id;
    const snippet = item.snippet
      ? `<span class="search-snippet">${esc(item.snippet)}</span>`
      : "";
    const fields = (item.matched_fields || []).join(", ");
    button.innerHTML = `
      <span class="search-hit-icon">${icon(SOURCE_ICON[item.source.kind] || "i-window")}</span>
      <span class="search-hit-main">
        <strong>${esc(item.title || item.object_id)}</strong>
        <span>${esc(sourceName(item.source))} · ${esc(formatTime(item.observed_at, true))}</span>
        ${snippet}
      </span>
      <span class="search-hit-side"><span class="chip">${esc(KIND_LABEL[item.kind] || item.kind)}</span><span>${esc(fields)}</span></span>`;
    button.addEventListener("click", () => selectItem(item));
    list.append(button);
  });
  grid.append(list);
}

async function runSearch() {
  const term = $("search-input").value.trim();
  if (!term) {
    await loadTimeline();
    return;
  }
  const params = baseFilterParams();
  params.set("q", term);
  params.set("limit", String(state.session?.max_limit || 200));
  const query = beginQuery("search");
  try {
    const result = await api(`/api/quick-search?${params.toString()}`, {
      signal: query.controller.signal,
      cache: "no-store",
    });
    if (!isCurrentQuery(query)) return;
    renderSearchResults(result, term);
  } catch (error) {
    if (query.controller.signal.aborted || error?.name === "AbortError" || !isCurrentQuery(query)) return;
    finishQuery(query);
    toast(error.message, true);
    return;
  }
  finishQuery(query);
}

function detailRow(label, value) {
  return `<div><dt>${esc(label)}</dt><dd>${esc(value || "未知")}</dd></div>`;
}

function renderGaps(gaps) {
  const list = $("gap-list");
  list.replaceChildren();
  if (!gaps?.length) {
    const empty = document.createElement("li");
    empty.className = "empty-copy";
    empty.textContent = "当前范围无已知缺口";
    list.append(empty);
    return;
  }
  gaps.forEach((gap) => {
    const li = document.createElement("li");
    li.className = "gap-item";
    li.innerHTML = `<strong>${esc(gapReasonLabel(gap.reason))}</strong><span>${esc(formatTime(gap.start, true))} — ${esc(formatTime(gap.end, true))}</span>`;
    list.append(li);
  });
}

function capabilityLabel(value) {
  return { supported: "支持", partial: "部分", view_only: "仅查看", unsupported: "不支持", unknown: "未知" }[value] || value;
}

function evidenceQueryAt() {
  return state.mode === "timeline" ? state.timeline?.query_at : state.session?.reference_at;
}

function evidenceImageReady() {
  const image = $("evidence-image");
  return Boolean(image && !image.hidden && image.getAttribute("src") && state.evidenceObjectUrl);
}

function layoutEvidenceImage() {
  const image = $("evidence-image");
  if (!image) return;
  if (!evidenceImageReady()) {
    image.style.removeProperty("width");
    image.style.removeProperty("height");
    return;
  }
  const panel = image.closest(".visual-panel");
  if (!panel) return;
  const baseWidth = Math.max(120, Math.min(260, panel.clientWidth - 24));
  image.style.width = `${Math.round(baseWidth * evidenceZoomPercent / 100)}px`;
  image.style.height = "auto";
}

function updateEvidenceZoomControls() {
  const zoomIn = $("evidence-zoom-in");
  const zoomOut = $("evidence-zoom-out");
  const zoomReset = $("evidence-zoom-reset");
  const zoomLevel = $("evidence-zoom-level");
  if (!zoomIn || !zoomOut || !zoomReset || !zoomLevel) return;
  const ready = evidenceImageReady();
  const index = EVIDENCE_ZOOM_STEPS.indexOf(evidenceZoomPercent);
  zoomLevel.textContent = `${evidenceZoomPercent}%`;
  zoomOut.disabled = !ready || index <= 0;
  zoomIn.disabled = !ready || index >= EVIDENCE_ZOOM_STEPS.length - 1;
  zoomReset.disabled = !ready || evidenceZoomPercent === 100;
}

function resetEvidenceZoom() {
  evidenceZoomPercent = 100;
  const image = $("evidence-image");
  if (evidenceImageReady()) {
    layoutEvidenceImage();
  } else if (image) {
    image.style.removeProperty("width");
    image.style.removeProperty("height");
  }
  const stage = document.querySelector(".visual-stage");
  if (stage) {
    stage.scrollLeft = 0;
    stage.scrollTop = 0;
  }
  updateEvidenceZoomControls();
}

function setEvidenceZoom(percent) {
  if (!evidenceImageReady() || !EVIDENCE_ZOOM_STEPS.includes(percent)) return;
  evidenceZoomPercent = percent;
  layoutEvidenceImage();
  updateEvidenceZoomControls();
  if (percent === 100) {
    const stage = document.querySelector(".visual-stage");
    if (stage) {
      stage.scrollLeft = 0;
      stage.scrollTop = 0;
    }
  }
}

function changeEvidenceZoom(direction) {
  const index = EVIDENCE_ZOOM_STEPS.indexOf(evidenceZoomPercent);
  const next = Math.max(0, Math.min(EVIDENCE_ZOOM_STEPS.length - 1, index + direction));
  setEvidenceZoom(EVIDENCE_ZOOM_STEPS[next]);
  if (EVIDENCE_ZOOM_STEPS[next] > 100 && state.evidenceDetail && state.evidenceLoadedFull !== state.evidenceDetail.evidence.id) {
    void loadEvidenceMedia(state.evidenceDetail, state.selected, true);
  }
}

function resetEvidenceMedia() {
  if (state.evidenceRequest) {
    state.evidenceRequest.abort();
    state.evidenceRequest = null;
  }
  if (state.evidenceObjectUrl) {
    URL.revokeObjectURL(state.evidenceObjectUrl);
    state.evidenceObjectUrl = null;
  }
  state.evidenceMediaKey = null;
  state.evidenceLoadedFull = null;
  const image = $("evidence-image");
  image.hidden = true;
  image.removeAttribute("src");
  resetEvidenceZoom();
}

function evidenceMediaKey(detail, at) {
  return `${detail.evidence.id}@${at}`;
}

function renderInspector() {
  const item = state.selected;
  if (!item) {
    $("inspector-title").textContent = "证据核对";
    $("inspector-subtitle").textContent = "选择一条记录查看画面与对象";
    $("object-details").innerHTML = detailRow("状态", "尚未选择记录");
    $("validity-details").innerHTML = detailRow("采样校验", "选择记录后显示");
    $("visual-empty").hidden = false;
    $("visual-empty").innerHTML = `${icon("i-image")}<span>未选择截图证据</span>`;
    $("visual-meta").textContent = "";
    return;
  }
  const detail = state.evidenceDetail?.evidence?.id === (item.evidence_id || item.id) ? state.evidenceDetail : null;
  const image = $("evidence-image");
  const empty = $("visual-empty");
  const visualMeta = $("visual-meta");
  if (detail) {
    image.hidden = detail.validity === "invalidated";
    empty.hidden = detail.validity !== "invalidated";
    if (detail.validity === "invalidated") {
      empty.innerHTML = `${icon("i-alert")}<span>${esc(detail.validity_reason || "证据内容不可用")}</span>`;
    } else {
      const at = evidenceQueryAt() || detail.query_at;
      const loaded = state.evidenceMediaKey === evidenceMediaKey(detail, at) && state.evidenceObjectUrl;
      image.hidden = !loaded;
      empty.hidden = Boolean(loaded);
      if (loaded) {
        image.src = state.evidenceObjectUrl;
        image.alt = item.title || "屏幕证据";
        layoutEvidenceImage();
      } else {
        image.removeAttribute("src");
        empty.innerHTML = `${icon("i-image")}<span>正在载入证据</span>`;
      }
    }
    visualMeta.textContent = `${detail.evidence.mime_type} · ${detail.evidence.width}×${detail.evidence.height}`;
  } else if (item.evidence_id) {
    image.hidden = true;
    image.removeAttribute("src");
    empty.hidden = false;
    empty.innerHTML = `${icon("i-image")}<span>正在载入证据</span>`;
    visualMeta.textContent = "载入中";
  } else {
    image.hidden = true;
    image.removeAttribute("src");
    empty.hidden = false;
    empty.innerHTML = `${icon("i-window")}<span>结构化记录无截图证据</span>`;
    visualMeta.textContent = KIND_LABEL[item.kind] || item.kind;
  }
  const related = detail?.related_observations?.[0];
  const subject = related || item;
  $("object-details").innerHTML = [
    detailRow("类型", KIND_LABEL[item.kind] || item.kind),
    detailRow("来源", `${SOURCE_LABEL[item.source.kind] || item.source.kind} · ${item.source.adapter}`),
    detailRow("标题", subject.title || item.title),
    detailRow("应用", subject.app || item.app),
    detailRow("项目", subject.project || item.project),
    detailRow("对象", subject.object_id || item.object_id),
    detailRow("网址/路径", subject.uri || item.uri),
    detailRow("恢复目标", subject.restore ? `${subject.restore.kind} · ${subject.restore.value}` : "仅查看或未知"),
    detailRow("能力", subject.capabilities ? `重开 ${capabilityLabel(subject.capabilities.reopen)} · 定位 ${capabilityLabel(subject.capabilities.locate)}` : "未知"),
  ].join("");
  const observedAt = detail?.observed_at || item.observed_at;
  const queryAt = detail?.query_at || evidenceQueryAt();
  const delta = detail?.delta_seconds ?? item.delta_seconds;
  const validity = detail?.validity || item.validity || "valid";
  const reason = detail?.validity_reason || item.validity_reason;
  $("validity-details").innerHTML = [
    detailRow("实际观测", formatTime(observedAt, true)),
    detailRow("查询时刻", formatTime(queryAt, true)),
    detailRow("时间差", formatDelta(delta)),
    detailRow("状态", stateLabel(validity)),
    detailRow("失效原因", reason || "无"),
    detailRow("版本依据", item.version ? `${item.version.kind}: ${item.version.value}` : "未记录"),
  ].join("");
  updateEvidenceZoomControls();
}

async function loadEvidenceMedia(detail, item, preferFull = false) {
  const at = evidenceQueryAt() || detail.query_at;
  const key = evidenceMediaKey(detail, at);
  const useFull = preferFull || !detail.thumbnail_path || evidenceZoomPercent > 100;
  const targetPath = useFull ? detail.content_path : detail.thumbnail_path;
  const controller = new AbortController();
  if (state.evidenceRequest) state.evidenceRequest.abort();
  state.evidenceRequest = controller;
  try {
    const response = await fetchAuthorized(
      `${targetPath}?at=${encodeURIComponent(at)}`,
      { signal: controller.signal, cache: "no-store" },
    );
    if (!response.ok) throw new Error(`证据内容不可用（${response.status}）`);
    const blob = await response.blob();
    if (controller.signal.aborted || state.evidenceRequest !== controller) return;
    const selectedStillMatches = state.selected
      && (state.selected.evidence_id || state.selected.id) === detail.evidence.id
      && state.evidenceDetail?.evidence?.id === detail.evidence.id;
    if (!selectedStillMatches) return;
    if (state.evidenceObjectUrl) URL.revokeObjectURL(state.evidenceObjectUrl);
    state.evidenceObjectUrl = URL.createObjectURL(blob);
    state.evidenceMediaKey = key;
    state.evidenceLoadedFull = useFull ? detail.evidence.id : null;
    state.evidenceRequest = null;
    renderInspector();
  } catch (error) {
    if (controller.signal.aborted || error?.name === "AbortError" || state.evidenceRequest !== controller) return;
    state.evidenceRequest = null;
    if (state.selected && (state.selected.evidence_id || state.selected.id) === detail.evidence.id) {
      state.evidenceDetail = null;
      state.selected.validity = "invalidated";
      state.selected.validity_reason = error.message;
      resetEvidenceMedia();
      renderInspector();
    }
  }
}

async function loadEvidenceItem(item) {
  const id = item.evidence_id || item.id;
  const at = evidenceQueryAt();
  const suffix = at ? `?at=${encodeURIComponent(at)}` : "";
  try {
    const detail = await api(`/api/evidence/${encodeURIComponent(id)}${suffix}`);
    if (state.selected && (state.selected.evidence_id || state.selected.id) === detail.evidence.id) {
      state.evidenceDetail = detail;
      if (detail.validity === "invalidated") resetEvidenceMedia();
      renderInspector();
      if (detail.validity !== "invalidated") await loadEvidenceMedia(detail, item);
    }
  } catch (error) {
    if (state.selected && (state.selected.evidence_id || state.selected.id) === id) {
      state.evidenceDetail = null;
      state.selected.validity = "invalidated";
      state.selected.validity_reason = error.message;
      resetEvidenceMedia();
      renderInspector();
    }
  }
}

function selectItem(item, loadVisual = true) {
  if (!item) return;
  state.selected = item;
  state.evidenceDetail = null;
  resetEvidenceMedia();
  $("inspector-title").textContent = item.title || item.object_id || "证据核对";
  $("inspector-subtitle").textContent = `${KIND_LABEL[item.kind] || item.kind} · ${sourceName(item.source)}`;
  $("clear-selection").hidden = false;
  $("delete-evidence").disabled = !(item.evidence_id || item.kind === "visual_evidence");
  document.querySelectorAll(".timeline-event, .search-hit").forEach((node) => {
    node.classList.toggle("selected", node.dataset.id === item.id && node.dataset.kind === item.kind);
  });
  renderInspector();
  if (loadVisual && (item.evidence_id || item.kind === "visual_evidence")) loadEvidenceItem(item);
}

const OCR_PHASE = {
  disabled: "已关闭", idle: "空闲", indexing: "正在索引", cancelled: "已取消", error: "出错",
};

function applyOcr(status) {
  state.ocr = status;
  const toggle = $("ocr-toggle");
  toggle.setAttribute("aria-checked", String(Boolean(status.enabled)));
  const chip = $("ocr-status");
  chip.textContent = OCR_PHASE[status.phase] || status.phase;
  chip.className = `status-chip${status.phase === "error" ? " error" : status.enabled ? " active" : ""}`;
  chip.title = status.last_error || "";
  const progress = status.progress;
  const percent = status.enabled
    ? clamp(progress?.percent ?? (progress?.total ? (progress.completed / progress.total) * 100 : 100), 0, 100)
    : 0;
  $("ocr-progress").style.width = `${percent}%`;
  $("ocr-counts").textContent = `${status.indexed_items} 已索引 · ${status.pending_items} 待处理`;
  $("ocr-cancel").hidden = !(status.enabled && (status.phase === "indexing" || (status.phase === "idle" && status.pending_items > 0)));
  clearInterval(state.ocrTimer);
  state.ocrTimer = null;
  if (status.enabled && (status.phase === "indexing" || (status.phase === "idle" && status.pending_items > 0))) {
    state.ocrTimer = setInterval(async () => {
      try {
        applyOcr(await api("/api/ocr"));
      } catch (error) {
        clearInterval(state.ocrTimer);
        toast(error.message, true);
      }
    }, 350);
  }
}

async function controlOcr(action) {
  try {
    const status = await api("/api/ocr", { method: "POST", body: { action } });
    applyOcr(status);
    toast(action === "enable" ? "OCR 已在空闲时开始处理" : action === "disable" ? "OCR 已关闭并释放工作资源" : "OCR 任务已更新");
  } catch (error) {
    toast(error.message, true);
  }
}

function applyTray(status) {
  state.tray = status;
  const granted = status.consent === "granted";
  const labels = {
    undecided: "尚未同意记录",
    denied: "已拒绝记录",
    unknown: "授权状态未知",
  };
  $("tray-dot").className = `dot ${!status.running || !granted ? "invalid" : status.paused ? "stale" : "valid"}`;
  $("tray-label").textContent = !status.running
    ? "托盘未运行"
    : granted
      ? status.paused ? "托盘已暂停" : "托盘运行中"
      : labels[status.consent] || "尚未同意记录";
  $("tray-pause").textContent = granted && status.paused ? "恢复" : "暂停";
  $("tray-pause").disabled = !status.running || !granted;

  const consentPanel = $("consent-panel");
  consentPanel.hidden = granted;
  if (!granted) {
    const copy = {
      undecided: "首次使用：允许 ThenDock 在隐私规则生效后记录本机工作现场？",
      denied: "记录已停止，历史记录仍可查看。",
      unknown: "无法确认记录授权，当前保持暂停。",
    };
    $("consent-status").textContent = copy[status.consent] || copy.unknown;
    $("consent-grant").disabled = false;
    $("consent-decline").disabled = status.consent === "denied";
  }
}

async function toggleTray() {
  if (!state.tray) return;
  try {
    applyTray(await api("/api/tray", { method: "POST", body: { paused: !state.tray.paused } }));
  } catch (error) {
    toast(error.message, true);
  }
}

async function controlConsent(decision) {
  try {
    const status = await api("/api/consent", { method: "POST", body: { decision } });
    applyTray(status);
    toast(decision === "grant" ? "记录授权已保存" : "已拒绝记录，未启动后台采集");
    await refreshStats();
  } catch (error) {
    toast(error.message, true);
  }
}

function clearSelection() {
  state.selected = null;
  state.evidenceDetail = null;
  resetEvidenceMedia();
  $("clear-selection").hidden = true;
  $("delete-evidence").disabled = true;
  document.querySelectorAll(".timeline-event.selected, .search-hit.selected").forEach((node) => node.classList.remove("selected"));
  renderInspector();
}

async function refreshStats() {
  try {
    const session = await api("/api/session");
    state.session = session;
    $("stat-observations").textContent = session.stats.observations;
    $("stat-evidence").textContent = session.stats.visual_evidence;
    $("stat-gaps").textContent = session.stats.gaps;
    applyOcr(session.ocr);
    applyTray(session.tray);
  } catch (_) {}
}

async function deleteSelected() {
  const item = state.selected;
  const button = $("delete-evidence");
  if (!item || button.disabled) return;
  if (!window.confirm("确认删除所选记录及其派生文本和待处理项？")) return;
  if (!window.confirm("再次确认：删除后无法恢复，是否继续？")) return;
  button.disabled = true;
  const filter = { from: item.observed_at, to: item.observed_at };
  try {
    const report = await api("/api/delete", {
      method: "POST",
      body: { filter, confirm: true, second_confirmation: true },
    });
    if (state.selected && state.selected.id === item.id && state.selected.kind === item.kind) {
      clearSelection();
    }
    await refreshStats();
    await loadTimeline();
    toast(`已删除 ${report.observations + report.visual_evidence} 条记录，清理 ${report.derived_items} 项派生文本`);
  } catch (error) {
    toast(error.message, true);
  } finally {
    if (state.selected && state.selected.id === item.id && state.selected.kind === item.kind) {
      button.disabled = !(item.evidence_id || item.kind === "visual_evidence");
    }
  }
}

async function closeWindow() {
  const closeButton = $("close-window");
  closeButton.disabled = true;
  if (nativeDesktop()) {
    window.ipc.postMessage("close-window");
    return;
  }
  try {
    const result = await api("/api/window/close", { method: "POST", body: {} });
    if (result.background_running) {
      document.querySelector(".topbar").hidden = true;
      document.querySelector(".filter-bar").hidden = true;
      document.querySelector(".workspace").hidden = true;
      document.querySelector(".statusbar").hidden = true;
      $("consent-panel").hidden = true;
      $("window-closed").hidden = false;
      toast("界面已关闭，托盘继续运行");
      return;
    }
    toast("界面进程正在退出");
  } catch (_) {
    toast("界面进程已退出，托盘保持运行");
  }
}

function bindEvents() {
  $("search-form").addEventListener("submit", (event) => {
    event.preventDefault();
    runSearch();
  });
  $("search-input").addEventListener("search", () => {
    if (!$("search-input").value.trim()) loadTimeline();
  });
  document.querySelectorAll("[data-theme-choice]").forEach((button) => {
    button.addEventListener("click", () => setThemePreference(button.dataset.themeChoice));
  });
  document.querySelectorAll("[data-granularity]").forEach((button) => {
    button.addEventListener("click", () => {
      state.granularity = button.dataset.granularity;
      document.querySelectorAll("[data-granularity]").forEach((item) => {
        item.setAttribute("aria-pressed", String(item === button));
      });
      if (state.mode === "search" && $("search-input").value.trim()) runSearch();
      else loadTimeline();
    });
  });
  ["date-filter", "from-filter", "to-filter", "source-filter", "app-filter", "project-filter"].forEach((id) => {
    $(id).addEventListener("change", () => {
      if (state.mode === "search" && $("search-input").value.trim()) runSearch();
      else loadTimeline();
    });
  });
  $("reset-filters").addEventListener("click", resetFilters);
  $("refresh-timeline").addEventListener("click", () => {
    if (state.mode === "search" && $("search-input").value.trim()) runSearch();
    else loadTimeline();
  });
  $("clear-selection").addEventListener("click", clearSelection);
  $("delete-evidence").addEventListener("click", deleteSelected);
  $("evidence-zoom-out").addEventListener("click", () => changeEvidenceZoom(-1));
  $("evidence-zoom-in").addEventListener("click", () => changeEvidenceZoom(1));
  $("evidence-zoom-reset").addEventListener("click", resetEvidenceZoom);
  window.addEventListener("resize", () => {
    if (evidenceImageReady()) layoutEvidenceImage();
  });
  $("ocr-toggle").addEventListener("click", () => controlOcr(state.ocr?.enabled ? "disable" : "enable"));
  $("ocr-cancel").addEventListener("click", () => controlOcr("cancel"));
  $("tray-pause").addEventListener("click", toggleTray);
  $("consent-grant").addEventListener("click", () => controlConsent("grant"));
  $("consent-decline").addEventListener("click", () => controlConsent("decline"));
  $("close-window").addEventListener("click", closeWindow);
  $("reopen-window").addEventListener("click", () => window.location.reload());
  window.addEventListener("resize", scheduleTimelineLayout);
  document.addEventListener("keydown", (event) => {
    if (event.altKey && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
      event.preventDefault();
      $("search-input").focus();
      $("search-input").select();
    } else if (event.key === "Escape" && document.activeElement === $("search-input")) {
      $("search-input").value = "";
      loadTimeline();
    } else if (event.key === "Escape" && state.selected) {
      clearSelection();
    }
  });
}

async function init() {
  initTheme();
  bindEvents();
  observeTimelineLayout();
  try {
    const session = await api("/api/session");
    applySession(session);
    await loadTimeline();
  } catch (error) {
    toast(error.message, true);
    $("timeline-summary").textContent = "无法连接本地服务";
  }
}

function focusItemById(kind, id, fallbackMeta) {
  let target = null;
  if (state.timeline?.lanes) {
    for (const lane of state.timeline.lanes) {
      const hit = (lane.items || []).find((item) => item.id === id && item.kind === kind);
      if (hit) {
        target = hit;
        break;
      }
    }
  }
  if (!target && state.search) {
    if (kind === "visual_evidence") {
      const hit = (state.search.visual_evidence || []).find((entry) => entry.evidence?.id === id);
      if (hit) target = searchHitToItem(hit, "visual_evidence");
    } else {
      const hit = (state.search.observations || []).find((entry) => entry.observation?.id === id);
      if (hit) target = searchHitToItem(hit, "observation");
    }
  }
  if (!target && fallbackMeta) {
    target = {
      id,
      kind,
      source: fallbackMeta.source || { kind: kind === "visual_evidence" ? "screen" : "other", adapter: "system" },
      observed_at: fallbackMeta.observed_at || new Date().toISOString(),
      recorded_at: fallbackMeta.observed_at || new Date().toISOString(),
      delta_seconds: 0,
      validity: "valid",
      validity_reason: null,
      title: fallbackMeta.title || (kind === "visual_evidence" ? `屏幕证据 · ${id}` : id),
      object_id: id,
      uri: fallbackMeta.uri || null,
      app: null,
      project: null,
      capabilities: null,
      restore: null,
      version: null,
      evidence_id: kind === "visual_evidence" ? id : null,
      display_id: null,
      mime_type: null,
      snippet: fallbackMeta.text || "",
      matched_fields: [],
    };
  }
  if (target) selectItem(target, true);
}

window.focusItemById = focusItemById;
window.addEventListener("DOMContentLoaded", init);
window.addEventListener("beforeunload", resetEvidenceMedia);
