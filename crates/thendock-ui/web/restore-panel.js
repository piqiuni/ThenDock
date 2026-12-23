"use strict";

(() => {
  const DISPOSITION_LABEL = {
    reopenable: "可重开",
    view_only: "仅查看",
    needs_confirmation: "需确认",
    unavailable: "不可用",
  };
  const STATUS_LABEL = {
    succeeded: "成功",
    skipped: "已跳过",
    failed: "失败",
    unknown: "结果未知",
  };
  const EVIDENCE_KIND_LABEL = {
    file_metadata: "文件元数据",
    git_head: "Git 提交",
    content_hash: "内容哈希",
    app_version: "应用版本",
  };

  const ui = {
    open: false,
    phase: "idle",
    plan: null,
    selected: new Set(),
    results: new Map(),
    confirmedIds: new Set(),
    error: null,
    notice: null,
    generation: 0,
    closing: false,
    lastFocus: null,
  };
  let nodes = null;

  function node(tag, className, text) {
    const element = document.createElement(tag);
    if (className) element.className = className;
    if (text !== undefined && text !== null) element.textContent = String(text);
    return element;
  }

  function resetUiData() {
    ui.phase = "idle";
    ui.plan = null;
    ui.selected = new Set();
    ui.results = new Map();
    ui.confirmedIds = new Set();
    ui.error = null;
    ui.notice = null;
    ui.closing = false;
  }

  function actionable(item) {
    return item.disposition === "reopenable" || item.disposition === "needs_confirmation";
  }

  function pendingPlanId() {
    if (!ui.plan) return null;
    return ["ready", "blocked"].includes(ui.phase) ? ui.plan.id : null;
  }

  function busy() {
    return ["loading", "confirming", "cancelling"].includes(ui.phase) || ui.closing;
  }

  function messageOf(error, fallback) {
    return error instanceof Error && error.message ? error.message : fallback;
  }

  function restoreableTimelineObservations() {
    if (state.mode !== "timeline" || !state.timeline?.lanes) return [];
    const unique = new Map();
    state.timeline.lanes.forEach((lane) => {
      (lane.items || []).forEach((item) => {
        if (
          item.kind === "observation" &&
          item.restore &&
          typeof item.restore.value === "string" &&
          item.restore.value.trim() &&
          !unique.has(item.id)
        ) {
          unique.set(item.id, item);
        }
      });
    });
    return [...unique.values()];
  }

  function evidenceText(evidence) {
    if (!evidence) return "未知";
    const kind = EVIDENCE_KIND_LABEL[evidence.kind] || evidence.kind || "版本证据";
    const value = evidence.value || "未知值";
    return evidence.detail ? `${kind}：${value} · ${evidence.detail}` : `${kind}：${value}`;
  }

  function renderVersionDiff(item) {
    const diff = item.version_diff;
    if (!diff) return null;
    if (!diff.changed) {
      const unchanged = node("div", "restore-version-ok");
      unchanged.append(node("span", "", diff.summary || "当前版本未变化。"));
      return unchanged;
    }
    const warning = node("div", "restore-version-warning");
    warning.append(
      node("strong", "", "版本已变化，仅打开当前版本"),
      node("span", "", diff.summary || "历史版本与当前版本不同。"),
    );
    if (diff.previous) {
      warning.append(node("span", "", `历史：${evidenceText(diff.previous)}`));
    }
    if (diff.current) {
      warning.append(node("span", "", `当前：${evidenceText(diff.current)}`));
    }
    warning.append(node("span", "", "不会覆盖或回滚当前内容。"));
    return warning;
  }

  function resultFor(item) {
    if (!ui.confirmedIds.has(item.id)) return null;
    return ui.results.get(item.id) || {
      item_id: item.id,
      status: "unknown",
      message: "恢复服务未返回该项结果，结果保持未知。",
      verified: false,
    };
  }

  function renderResult(item) {
    const result = resultFor(item);
    if (!result) {
      if (ui.phase === "completed" && actionable(item)) {
        return node("div", "restore-unselected", "未选择执行");
      }
      return null;
    }
    const status = STATUS_LABEL[result.status] ? result.status : "unknown";
    const box = node("div", "restore-result");
    box.dataset.status = status;
    box.dataset.itemId = item.id;
    const head = node("div", "restore-result-head");
    head.append(
      node("strong", "", STATUS_LABEL[status]),
      node("span", "restore-result-chip", result.verified ? "独立验证：是" : "独立验证：否"),
      node("span", "restore-result-chip", `状态：${status}`),
    );
    box.append(head, node("div", "restore-result-message", result.message || "没有附加说明"));
    return box;
  }

  function toggleSelection(item, checked) {
    if (ui.phase !== "ready" || !actionable(item)) return;
    if (checked) ui.selected.add(item.id);
    else ui.selected.delete(item.id);
    ui.error = null;
    renderRestorePanel();
  }

  function renderPlanItem(item) {
    const card = node("article", "restore-item");
    card.dataset.itemId = item.id;
    card.dataset.disposition = item.disposition;

    const head = node("div", "restore-item-head");
    const select = node("label", "restore-item-select");
    const checkbox = document.createElement("input");
    checkbox.type = "checkbox";
    checkbox.className = "restore-item-checkbox";
    checkbox.dataset.itemId = item.id;
    checkbox.dataset.disposition = item.disposition;
    checkbox.checked = ui.selected.has(item.id);
    checkbox.disabled = !actionable(item) || ui.phase !== "ready";
    checkbox.setAttribute("aria-label", `选择恢复 ${item.title || item.id}`);
    checkbox.addEventListener("change", () => toggleSelection(item, checkbox.checked));
    select.append(checkbox, node("span", "restore-item-title", item.title || item.id));
    const disposition = node(
      "span",
      `restore-disposition ${item.disposition}`,
      DISPOSITION_LABEL[item.disposition] || item.disposition,
    );
    head.append(select, disposition);
    card.append(head);

    const meta = node("div", "restore-item-meta");
    meta.append(
      node("span", "", `适配器：${item.adapter_id || "未知"}`),
      node("span", "", `来源：${item.source_kind || "未知"}`),
    );
    card.append(meta);
    if (item.proposed_action) {
      card.append(node("p", "restore-item-action", item.proposed_action));
    }
    if (item.reason) {
      card.append(node("p", "restore-item-reason", item.reason));
    }
    const version = renderVersionDiff(item);
    if (version) card.append(version);
    const result = renderResult(item);
    if (result) card.append(result);
    return card;
  }

  function renderRestorePanel() {
    if (!nodes) return;
    const loading = ui.phase === "loading";
    nodes.panel.setAttribute("aria-busy", String(loading || ui.phase === "confirming" || ui.phase === "cancelling"));
    nodes.openButton.setAttribute("aria-expanded", String(ui.open));
    nodes.loading.hidden = !loading;
    nodes.error.hidden = !ui.error;
    nodes.error.textContent = ui.error || "";
    nodes.notice.hidden = !ui.notice;
    nodes.notice.textContent = ui.notice || "";

    const hasPlan = Boolean(ui.plan && Array.isArray(ui.plan.items));
    nodes.preview.hidden = !hasPlan || loading;
    if (hasPlan) {
      const total = ui.plan.items.length;
      const selected = ui.phase === "ready" ? ui.selected.size : 0;
      const selectedText = ui.phase === "ready" ? `已选 ${selected} 项` : "选择已锁定";
      nodes.summary.textContent = `计划 ${ui.plan.id} · 共 ${total} 项 · ${selectedText} · 仅打开当前版本，不覆盖历史`;
      nodes.preview.dataset.planId = ui.plan.id;
      nodes.warnings.replaceChildren(...(ui.plan.warnings || []).map((warning) => node("li", "", warning)));
      nodes.items.replaceChildren(...ui.plan.items.map(renderPlanItem));
    } else {
      nodes.summary.textContent = "";
      delete nodes.preview.dataset.planId;
      nodes.warnings.replaceChildren();
      nodes.items.replaceChildren();
    }

    nodes.confirm.disabled = ui.phase !== "ready" || ui.selected.size === 0;
    nodes.confirm.textContent = ui.phase === "confirming"
      ? "正在确认…"
      : ui.phase === "completed"
        ? "计划已确认"
        : ui.phase === "blocked"
          ? "确认已阻止"
          : "确认恢复所选";
    nodes.cancel.disabled = !pendingPlanId() || ui.phase === "cancelling" || ui.closing;
    nodes.cancel.textContent = ui.phase === "cancelling" || ui.closing ? "正在取消…" : "取消计划";
    nodes.close.disabled = ui.phase === "confirming" || ui.phase === "cancelling" || ui.closing;
  }

  function showRestorePanel(open) {
    ui.open = open;
    nodes.scrim.hidden = !open;
    nodes.panel.hidden = !open;
    document.body.classList.toggle("restore-open", open);
    nodes.openButton.setAttribute("aria-expanded", String(open));
  }

  async function cancelOrphan(planId) {
    if (!planId) return;
    try {
      await api("/api/restore/cancel", {
        method: "POST",
        body: { plan_id: planId },
      });
    } catch (_) {}
  }

  async function previewRestore(observationIds) {
    const generation = ++ui.generation;
    ui.phase = "loading";
    ui.plan = null;
    ui.selected = new Set();
    ui.results = new Map();
    ui.confirmedIds = new Set();
    ui.error = null;
    ui.notice = null;
    renderRestorePanel();
    try {
      const response = await api("/api/restore/preview", {
        method: "POST",
        body: { observation_ids: observationIds, overwrite: false },
      });
      if (generation !== ui.generation || !ui.open) {
        await cancelOrphan(response?.plan?.id);
        return;
      }
      if (
        !response ||
        response.overwrite === true ||
        !response.plan ||
        !Array.isArray(response.plan.items) ||
        response.plan.items.length === 0
      ) {
        throw new Error("恢复服务返回了无效的运行前预览。");
      }
      ui.plan = response.plan;
      ui.phase = "ready";
      renderRestorePanel();
    } catch (error) {
      if (generation !== ui.generation || !ui.open) return;
      ui.phase = "error";
      ui.plan = null;
      ui.error = `无法生成恢复计划：${messageOf(error, "请求失败")}`;
      renderRestorePanel();
      toast(ui.error, true);
    }
  }

  async function openRestorePanel() {
    if (ui.open || busy()) return;
    ui.lastFocus = document.activeElement;
    resetUiData();
    showRestorePanel(true);
    renderRestorePanel();
    nodes.close.focus();
    if (state.mode !== "timeline") {
      ui.phase = "error";
      ui.error = "请先退出搜索结果，再从当前时间轴生成恢复计划。";
      renderRestorePanel();
      return;
    }
    const targets = restoreableTimelineObservations();
    if (!targets.length) {
      ui.phase = "error";
      ui.error = "当前时间轴没有包含可恢复目标的观测。";
      renderRestorePanel();
      return;
    }
    await previewRestore(targets.map((item) => item.id));
  }

  async function cancelPlan() {
    const planId = pendingPlanId();
    if (!planId || busy()) return;
    const previousPhase = ui.phase;
    const generation = ++ui.generation;
    ui.phase = "cancelling";
    ui.error = null;
    ui.notice = null;
    renderRestorePanel();
    try {
      const response = await api("/api/restore/cancel", {
        method: "POST",
        body: { plan_id: planId },
      });
      if (generation !== ui.generation) return;
      if (response?.plan_id !== planId || response?.cancelled !== true) {
        throw new Error("恢复服务未确认取消该计划。");
      }
      ui.selected = new Set();
      ui.phase = "cancelled";
      ui.notice = "计划已取消，未启动任何目标。";
      renderRestorePanel();
      toast(ui.notice);
    } catch (error) {
      if (generation !== ui.generation) return;
      ui.phase = previousPhase;
      ui.error = `无法取消恢复计划：${messageOf(error, "请求失败")}`;
      renderRestorePanel();
      toast(ui.error, true);
    }
  }

  async function confirmPlan() {
    if (ui.phase !== "ready" || !ui.plan) return;
    const approved = ui.plan.items
      .filter((item) => actionable(item) && ui.selected.has(item.id))
      .map((item) => item.id);
    if (!approved.length) return;
    const planId = ui.plan.id;
    const generation = ++ui.generation;
    ui.phase = "confirming";
    ui.error = null;
    ui.notice = null;
    renderRestorePanel();
    try {
      const response = await api("/api/restore/confirm", {
        method: "POST",
        body: {
          plan_id: planId,
          approved_item_ids: approved,
          second_confirmation: false,
        },
      });
      if (generation !== ui.generation) return;
      if (response?.plan_id !== planId || !Array.isArray(response?.items)) {
        throw new Error("恢复服务返回了无效的执行结果。");
      }
      ui.results = new Map(response.items.map((result) => [result.item_id, result]));
      ui.confirmedIds = new Set(approved);
      ui.selected = new Set();
      ui.phase = "completed";
      const counts = { succeeded: 0, skipped: 0, failed: 0, unknown: 0 };
      approved.forEach((itemId) => {
        const status = ui.results.get(itemId)?.status;
        counts[STATUS_LABEL[status] ? status : "unknown"] += 1;
      });
      ui.notice = `执行完成：成功 ${counts.succeeded}，跳过 ${counts.skipped}，失败 ${counts.failed}，结果未知 ${counts.unknown}。`;
      renderRestorePanel();
      toast(ui.notice, counts.failed > 0 || counts.unknown > 0);
    } catch (error) {
      if (generation !== ui.generation) return;
      ui.phase = "blocked";
      ui.error = `无法确认恢复：${messageOf(error, "请求失败")}`;
      renderRestorePanel();
      toast(ui.error, true);
    }
  }

  async function closeRestorePanel() {
    if (!ui.open || ui.phase === "confirming" || ui.phase === "cancelling" || ui.closing) return;
    const planId = pendingPlanId();
    if (planId) {
      ui.closing = true;
      renderRestorePanel();
      try {
        await api("/api/restore/cancel", {
          method: "POST",
          body: { plan_id: planId },
        });
      } catch (error) {
        toast(messageOf(error, "恢复计划未能取消"), true);
      }
    }
    ui.generation += 1;
    ui.open = false;
    resetUiData();
    showRestorePanel(false);
    if (ui.lastFocus && typeof ui.lastFocus.focus === "function") {
      ui.lastFocus.focus();
    }
    ui.lastFocus = null;
  }

  function initRestorePanel() {
    const ids = [
      "open-restore-panel", "restore-scrim", "restore-panel", "restore-close",
      "restore-loading", "restore-error", "restore-notice", "restore-preview",
      "restore-summary", "restore-warnings", "restore-items", "restore-cancel",
      "restore-confirm",
    ];
    const found = Object.fromEntries(ids.map((id) => [id, document.getElementById(id)]));
    if (ids.some((id) => !found[id])) return;
    nodes = {
      openButton: found["open-restore-panel"],
      scrim: found["restore-scrim"],
      panel: found["restore-panel"],
      close: found["restore-close"],
      loading: found["restore-loading"],
      error: found["restore-error"],
      notice: found["restore-notice"],
      preview: found["restore-preview"],
      summary: found["restore-summary"],
      warnings: found["restore-warnings"],
      items: found["restore-items"],
      cancel: found["restore-cancel"],
      confirm: found["restore-confirm"],
    };
    nodes.openButton.addEventListener("click", () => void openRestorePanel());
    nodes.close.addEventListener("click", () => void closeRestorePanel());
    nodes.scrim.addEventListener("click", () => void closeRestorePanel());
    nodes.cancel.addEventListener("click", () => void cancelPlan());
    nodes.confirm.addEventListener("click", () => void confirmPlan());
    document.addEventListener("keydown", (event) => {
      if (ui.open && event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        void closeRestorePanel();
      }
    }, true);
    window.addEventListener("beforeunload", () => {
      ui.generation += 1;
      ui.open = false;
    });
    renderRestorePanel();
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", initRestorePanel, { once: true });
  } else {
    initRestorePanel();
  }
})();
