"use strict";

(() => {
  const MODULE_LABEL = {
    activity: "前台活动",
    screen_capture: "屏幕采集",
    ocr: "本地 OCR",
    indexing: "索引",
    compression: "压缩",
    agent_adapters: "Agent 适配器",
    restore_adapters: "恢复适配器",
    mcp: "MCP",
  };

  const TRIGGER_LABEL = {
    battery: "电池供电",
    high_load: "系统高负载",
    gaming: "游戏场景",
    presentation: "演示场景",
    low_disk: "磁盘空间不足",
    monthly_storage_budget: "月度存储预算",
  };

  let panel;
  let trigger;
  let moduleList;
  let resources;
  let failClosed;
  let resetButton;
  let refreshButton;
  let closeButton;
  let currentPanel = null;
  let currentResources = null;
  let busy = false;

  function moduleName(module) {
    return MODULE_LABEL[module] || module;
  }

  function reasonText(reason) {
    if (!reason) return "当前不可用";
    if (reason.kind === "user_disabled") return "用户已关闭";
    if (reason.kind === "dependency_disabled") {
      const dependencies = (reason.dependencies || []).map(moduleName).join("、");
      return `依赖模块未生效：${dependencies}`;
    }
    if (reason.kind === "policy_deferred") {
      const triggers = (reason.triggers || []).map((item) => TRIGGER_LABEL[item] || item).join("、");
      return triggers ? `资源策略延后：${triggers}` : "资源策略延后";
    }
    if (reason.kind === "configuration_unavailable") {
      return "配置不可读，已按 fail_closed 停用";
    }
    return "当前不可用";
  }

  function setBusy(value) {
    busy = value;
    if (trigger) trigger.disabled = value;
    if (resetButton) resetButton.disabled = value;
    if (refreshButton) refreshButton.disabled = value;
    panel?.setAttribute("aria-busy", String(value));
  }

  function renderResources() {
    if (!resources) return;
    const data = currentResources;
    if (!data) {
      resources.innerHTML = '<p class="modules-muted">暂无资源快照</p>';
      return;
    }
    const store = data.store || {};
    const runtime = data.runtime || {};
    const cards = [
      ["观测", store.observations ?? 0],
      ["工作区", store.snapshots ?? 0],
      ["证据", store.visual_evidence ?? 0],
      ["缺口", store.gaps ?? 0],
      ["采集显示", `${runtime.enabled_displays ?? 0}/${runtime.known_displays ?? 0}`],
      ["捕获缓冲", `${runtime.buffered_frame_bytes ?? 0} B`],
    ];
    const triggerNames = (data.modules?.triggers || [])
      .map((item) => TRIGGER_LABEL[item] || item)
      .join("、");
    resources.innerHTML = `
      <div class="module-metrics">
        ${cards.map(([label, value]) => `<div><span>${esc(label)}</span><strong>${esc(value)}</strong></div>`).join("")}
      </div>
      <dl class="module-runtime-details">
        ${detailRow("调度器", runtime.scheduler_running ? (runtime.scheduler_paused ? "已暂停" : "运行中") : "已停止")}
        ${detailRow("记录状态", runtime.recording_state || "未知")}
        ${detailRow("活动任务", `${runtime.activity_live ? "生效" : "未生效"} · ${runtime.activity_runs ?? 0} 次运行`)}
        ${detailRow("捕获任务", `${runtime.capture_live ? "生效" : "未生效"} · ${runtime.capture_runs ?? 0} 次运行`)}
        ${detailRow("保留任务", `${runtime.retention_live ? "生效" : "未生效"} · ${runtime.retention_runs ?? 0} 次运行`)}
        ${detailRow("Agent 同步", `${runtime.agent_sync_live ? "生效" : "未生效"} · ${runtime.agent_sync_runs ?? 0} 次 · ${runtime.agent_sync_configured_sources ?? 0} 源 · +${runtime.agent_sync_observations_inserted ?? 0}`)}
        ${detailRow("策略延后原因", triggerNames || "无")}
        ${detailRow("资源快照", formatTime(data.observed_at, true))}
      </dl>`;
  }

  function renderPanel() {
    const panelData = currentPanel;
    if (!panelData) return;
    const state = panelData.state || {};
    const configured = new Set(state.configured_modules || []);
    const effective = new Set(state.effective_modules || []);
    failClosed.hidden = !state.fail_closed;
    moduleList.replaceChildren();
    for (const availability of panelData.modules || []) {
      const module = availability.module;
      const row = document.createElement("article");
      row.className = "module-row";
      row.dataset.module = module;
      const enabled = configured.has(module);
      const active = effective.has(module);
      const reasons = (availability.reasons || []).map(reasonText).join("；");
      row.innerHTML = `
        <div class="module-row-copy">
          <strong>${esc(moduleName(module))}</strong>
          <span>${enabled ? "配置为开启" : "配置为关闭"} · ${active ? "当前生效" : "当前未生效"}</span>
          <small class="module-reason${reasons ? "" : " ok"}">${esc(reasons || "正常运行")}</small>
        </div>
        <button class="switch module-switch" type="button" role="switch"
          aria-label="${esc(moduleName(module))}" aria-checked="${String(enabled)}"
          title="${esc(enabled ? `关闭${moduleName(module)}` : `开启${moduleName(module)}`)}">
          <span class="switch-track"><span class="switch-thumb"></span></span>
        </button>`;
      const toggle = row.querySelector("button");
      toggle.disabled = busy || state.fail_closed;
      toggle.addEventListener("click", () => toggleModule(module, !enabled));
      moduleList.append(row);
    }
    renderResources();
  }

  async function loadAll() {
    if (busy) return;
    setBusy(true);
    try {
      const [nextPanel, nextResources] = await Promise.all([
        api("/api/modules"),
        api("/api/resources"),
      ]);
      currentPanel = nextPanel;
      currentResources = nextResources;
      renderPanel();
    } catch (error) {
      toast(error.message, true);
    } finally {
      setBusy(false);
      if (currentPanel) {
        for (const toggle of moduleList.querySelectorAll("button")) toggle.disabled = Boolean(currentPanel.state?.fail_closed);
      }
    }
  }

  async function toggleModule(module, enabled) {
    if (busy) return;
    setBusy(true);
    try {
      currentPanel = await api("/api/modules/toggle", { method: "POST", body: { module, enabled } });
      currentResources = await api("/api/resources");
      renderPanel();
    } catch (error) {
      toast(error.message, true);
      renderPanel();
    } finally {
      setBusy(false);
      if (currentPanel) {
        for (const toggle of moduleList.querySelectorAll("button")) toggle.disabled = Boolean(currentPanel.state?.fail_closed);
      }
    }
  }

  async function resetModules() {
    if (busy) return;
    setBusy(true);
    try {
      currentPanel = await api("/api/modules/reset", { method: "POST", body: {} });
      currentResources = await api("/api/resources");
      renderPanel();
      toast("已恢复默认模块配置");
    } catch (error) {
      toast(error.message, true);
      renderPanel();
    } finally {
      setBusy(false);
      if (currentPanel) {
        for (const toggle of moduleList.querySelectorAll("button")) toggle.disabled = Boolean(currentPanel.state?.fail_closed);
      }
    }
  }

  function openPanel() {
    panel.hidden = false;
    document.body.classList.add("modules-open");
    loadAll();
    closeButton.focus();
  }

  function closePanel() {
    panel.hidden = true;
    document.body.classList.remove("modules-open");
    trigger.focus();
  }

  document.addEventListener("DOMContentLoaded", () => {
    panel = $("modules-panel");
    trigger = $("open-modules");
    moduleList = $("modules-list");
    resources = $("resource-stats");
    failClosed = $("modules-fail-closed");
    resetButton = $("reset-modules");
    refreshButton = $("refresh-modules");
    closeButton = $("close-modules");
    if (!panel || !trigger) return;
    trigger.addEventListener("click", openPanel);
    closeButton.addEventListener("click", closePanel);
    refreshButton.addEventListener("click", loadAll);
    resetButton.addEventListener("click", resetModules);
    panel.addEventListener("click", (event) => {
      if (event.target === panel) closePanel();
    });
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && !panel.hidden) {
        event.preventDefault();
        event.stopPropagation();
        closePanel();
      }
    }, true);
  });
})();
