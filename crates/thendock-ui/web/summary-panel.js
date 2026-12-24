"use strict";

(() => {
  const GAP_LABELS = {
    paused: "已暂停",
    locked: "工作站锁定",
    idle: "离席空闲",
    privacy_excluded: "隐私排除",
    privacy_uncertain: "隐私状态不明",
    capture_error: "采集错误",
    disabled: "模块停用",
    shutdown: "关机",
    crash: "异常退出",
    budget: "资源降级",
    high_load: "高负载",
    battery: "电量保护",
    gaming: "游戏模式",
    presentation: "演示模式",
    unknown: "原因未知",
  };

  let nodes = null;
  let open = false;
  let rangeMode = "day";
  let loading = false;
  let lastFocus = null;

  function formatDuration(ms) {
    const totalSeconds = Math.max(0, Math.floor(Number(ms || 0) / 1000));
    const hours = Math.floor(totalSeconds / 3600);
    const minutes = Math.floor((totalSeconds % 3600) / 60);
    const seconds = totalSeconds % 60;
    if (hours > 0) return `${hours}h ${minutes}m`;
    if (minutes > 0) return `${minutes}m ${seconds}s`;
    return `${seconds}s`;
  }

  function showPanel(visible) {
    open = visible;
    nodes.scrim.hidden = !visible;
    nodes.panel.hidden = !visible;
    nodes.openButton.setAttribute("aria-expanded", String(visible));
    if (visible) {
      lastFocus = document.activeElement;
      nodes.close.focus();
      void loadSummary();
    } else if (lastFocus && typeof lastFocus.focus === "function") {
      lastFocus.focus();
      lastFocus = null;
    }
  }

  function renderBucketList(container, items, totalMs, labelFn) {
    container.replaceChildren();
    if (!Array.isArray(items) || !items.length) {
      const empty = document.createElement("p");
      empty.className = "modules-muted";
      empty.textContent = "当前范围暂无数据";
      container.append(empty);
      return;
    }
    const base = Math.max(1, Number(totalMs || 0));
    items.forEach((item) => {
      const row = document.createElement("div");
      row.className = "summary-bar-row";
      const pct = Math.min(100, Math.round((Number(item.duration_ms || 0) / base) * 100));
      const label = labelFn ? labelFn(item) : item.name;
      const count = item.segments ?? item.count ?? 0;
      row.innerHTML = `
        <div class="summary-bar-meta">
          <strong>${esc(label)}</strong>
          <span>${esc(formatDuration(item.duration_ms))} · ${esc(String(count))} 段</span>
        </div>
        <div class="progress-track" aria-hidden="true"><div class="progress-fill" style="width:${pct}%"></div></div>`;
      container.append(row);
    });
  }

  function renderDays(container, days) {
    container.replaceChildren();
    if (!Array.isArray(days) || !days.length) {
      const empty = document.createElement("p");
      empty.className = "modules-muted";
      empty.textContent = "当前范围暂无按日统计";
      container.append(empty);
      return;
    }
    days.forEach((day) => {
      const row = document.createElement("div");
      row.className = "settings-row";
      row.innerHTML = `
        <div class="settings-row-copy">
          <strong>${esc(day.day)}</strong>
          <span>有效 ${esc(formatDuration(day.active_ms))} · 缺口 ${esc(formatDuration(day.gap_ms))} · ${esc(String(day.segments))} 段</span>
        </div>`;
      container.append(row);
    });
  }

  function buildParams() {
    const params = new URLSearchParams();
    const tzOffset = -new Date().getTimezoneOffset();
    params.set("timezone_offset_minutes", String(tzOffset));
    const dateValue = $("date-filter")?.value;
    if (rangeMode === "7d") {
      const endBase = dateValue ? new Date(`${dateValue}T23:59:59`) : new Date();
      const end = new Date(endBase.getTime() + 1000);
      const start = new Date(end.getTime() - 7 * 24 * 3600 * 1000);
      params.set("from", start.toISOString());
      params.set("to", end.toISOString());
    } else if (dateValue) {
      params.set("date", dateValue);
    }
    const app = $("app-filter")?.value;
    const project = $("project-filter")?.value;
    if (app) params.set("app", app);
    if (project) params.set("project", project);
    return params;
  }

  function updateRangeButtons() {
    nodes.rangeButtons.forEach((btn) => {
      btn.setAttribute("aria-pressed", String(btn.dataset.summaryRange === rangeMode));
    });
  }

  async function loadSummary() {
    if (loading) return;
    loading = true;
    nodes.panel.setAttribute("aria-busy", "true");
    nodes.status.hidden = false;
    nodes.status.className = "restore-alert";
    nodes.status.textContent = "正在汇总活动时长…";
    try {
      const data = await api(`/api/activity/summary?${buildParams().toString()}`, {
        cache: "no-store",
      });
      nodes.status.hidden = true;
      nodes.kpiActive.textContent = formatDuration(data.active_ms);
      nodes.kpiGap.textContent = formatDuration(data.total_gap_ms);
      nodes.kpiUnobserved.textContent = formatDuration(data.unobserved_ms);
      nodes.windowLabel.textContent = `${formatTime(data.from, true)} — ${formatTime(data.to, true)} · ${data.segment_count} 段活动 / ${data.gap_count} 个缺口`;
      renderBucketList(nodes.byApp, data.by_app, data.active_ms);
      renderBucketList(nodes.byProject, data.by_project, data.active_ms);
      renderDays(nodes.byDay, data.by_day);
      renderBucketList(
        nodes.byGap,
        data.gaps_by_reason,
        data.total_gap_ms,
        (item) => GAP_LABELS[item.reason] || GAP_LABELS.unknown,
      );
    } catch (error) {
      nodes.status.hidden = false;
      nodes.status.className = "restore-alert error";
      nodes.status.textContent = `无法加载活动统计：${error?.message || "请求失败"}`;
    } finally {
      loading = false;
      nodes.panel.setAttribute("aria-busy", "false");
    }
  }

  function initSummaryPanel() {
    const ids = [
      "open-summary-panel", "summary-scrim", "summary-panel", "summary-close",
      "summary-refresh", "summary-status", "summary-window",
      "summary-kpi-active", "summary-kpi-gap", "summary-kpi-unobserved",
      "summary-by-app", "summary-by-project", "summary-by-day", "summary-by-gap",
    ];
    const found = Object.fromEntries(ids.map((id) => [id, document.getElementById(id)]));
    if (ids.some((id) => !found[id])) return;
    nodes = {
      openButton: found["open-summary-panel"],
      scrim: found["summary-scrim"],
      panel: found["summary-panel"],
      close: found["summary-close"],
      refresh: found["summary-refresh"],
      status: found["summary-status"],
      windowLabel: found["summary-window"],
      kpiActive: found["summary-kpi-active"],
      kpiGap: found["summary-kpi-gap"],
      kpiUnobserved: found["summary-kpi-unobserved"],
      byApp: found["summary-by-app"],
      byProject: found["summary-by-project"],
      byDay: found["summary-by-day"],
      byGap: found["summary-by-gap"],
      rangeButtons: Array.from(found["summary-panel"].querySelectorAll("[data-summary-range]")),
    };
    nodes.openButton.addEventListener("click", () => showPanel(true));
    nodes.close.addEventListener("click", () => showPanel(false));
    nodes.scrim.addEventListener("click", () => showPanel(false));
    nodes.refresh.addEventListener("click", () => void loadSummary());
    nodes.rangeButtons.forEach((btn) => {
      btn.addEventListener("click", () => {
        rangeMode = btn.dataset.summaryRange || "day";
        updateRangeButtons();
        void loadSummary();
      });
    });
    document.addEventListener("keydown", (event) => {
      if (open && event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        showPanel(false);
      }
    }, true);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", initSummaryPanel, { once: true });
  } else {
    initSummaryPanel();
  }
})();
