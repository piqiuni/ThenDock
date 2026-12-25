"use strict";

(() => {
  let panel;
  let trigger;
  let closeButton;
  let refreshButton;
  let privacyList;
  let privacyForm;
  let ruleKind;
  let rulePattern;
  let resetPrivacyButton;
  let retentionInput;
  let quotaInput;
  let storageUsage;
  let purgeButton;
  let autostartInput;
  let hotkeyInput;
  let officeSuiteSelect;
  let prefsForm;
  let displaysList;
  let templatesBar;
  let agentsList;
  let aiStatus;
  let aiForm;
  let aiEnabledInput;
  let aiProgramInput;
  let aiArgsInput;
  let aiSaveButton;
  let grantsList;
  let auditList;
  let snapshot = null;
  let busy = false;

  const KIND_LABEL = {
    process: "进程",
    window_title: "窗口标题",
    website: "网址",
  };

  const AGENT_LABEL = {
    antigravity: "Antigravity (agy) 会话目录",
    chatgpt_web: "ChatGPT Web 导出",
    cherry_studio: "Cherry Studio 备份 / 会话目录",
    claude_code: "Claude Code 项目目录",
    codex: "Codex 会话目录",
    cursor: "Cursor 本地存储",
    opencode: "OpenCode 会话目录",
  };

  function formatBytes(bytes) {
    const num = Number(bytes || 0);
    if (num >= 1_000_000_000) return `${(num / 1_000_000_000).toFixed(2)} GB`;
    if (num >= 1_000_000) return `${(num / 1_000_000).toFixed(1)} MB`;
    if (num >= 1_000) return `${(num / 1_000).toFixed(1)} KB`;
    return `${num} B`;
  }

  function setBusy(value) {
    busy = value;
    panel?.setAttribute("aria-busy", String(value));
    [refreshButton, resetPrivacyButton, purgeButton].forEach((button) => {
      if (button) button.disabled = value;
    });
  }

  function renderPrivacyRules(rules) {
    privacyList.replaceChildren();
    if (!Array.isArray(rules) || !rules.length) {
      privacyList.innerHTML = '<p class="modules-muted">暂无排除规则</p>';
      return;
    }
    rules.forEach((rule) => {
      const row = document.createElement("div");
      row.className = "settings-row";
      row.innerHTML = `
        <div class="settings-row-copy">
          <strong>${esc(rule.pattern)}</strong>
          <span>${esc(KIND_LABEL[rule.kind] || rule.kind)} · ${esc(rule.id)}</span>
        </div>
        <div class="settings-row-actions">
          <button class="text-button" type="button" data-action="toggle">${rule.enabled ? "禁用" : "启用"}</button>
          <button class="text-button danger" type="button" data-action="remove">删除</button>
        </div>`;
      row.querySelector('[data-action="toggle"]').addEventListener("click", () => {
        void mutatePrivacy({ action: "toggle", id: rule.id, enabled: !rule.enabled });
      });
      row.querySelector('[data-action="remove"]').addEventListener("click", () => {
        void mutatePrivacy({ action: "remove", id: rule.id });
      });
      privacyList.append(row);
    });
  }

  function renderStorage(storage) {
    if (!storage) return;
    const pct = storage.monthly_budget_bytes > 0
      ? Math.min(100, Math.round((storage.used_bytes / storage.monthly_budget_bytes) * 100))
      : 0;
    const warn = storage.monthly_budget_exceeded || storage.low_disk;
    storageUsage.innerHTML = `
      <div class="settings-storage-meta">
        <span>已占用 <strong>${esc(formatBytes(storage.used_bytes))}</strong> / 配额 ${esc(formatBytes(storage.monthly_budget_bytes))}（${pct}%）</span>
        <span>磁盘可用 ${esc(formatBytes(storage.disk_free_bytes))}${warn ? " · 已触达预算或低盘保护" : ""}</span>
      </div>
      <div class="progress-track" aria-hidden="true"><div class="progress-fill" style="width:${pct}%"></div></div>`;
  }

  function renderGrants(grants) {
    grantsList.replaceChildren();
    if (!Array.isArray(grants) || !grants.length) {
      grantsList.innerHTML = '<p class="modules-muted">暂无已配置授权</p>';
      return;
    }
    grants.forEach((grant) => {
      const row = document.createElement("div");
      row.className = "settings-row";
      const perms = Array.isArray(grant.permissions) ? grant.permissions.join(", ") : "";
      row.innerHTML = `
        <div class="settings-row-copy">
          <strong>${esc(grant.principal_id)}</strong>
          <span>${grant.revoked ? "已吊销" : "生效中"}${perms ? ` · ${esc(perms)}` : ""}</span>
        </div>
        <div class="settings-row-actions">
          <button class="text-button danger" type="button"${grant.revoked ? " disabled" : ""}>吊销</button>
        </div>`;
      const btn = row.querySelector("button");
      if (!grant.revoked) {
        btn.addEventListener("click", () => void revokeGrant(grant.principal_id));
      }
      grantsList.append(row);
    });
  }

  function renderAudit(events) {
    auditList.replaceChildren();
    if (!Array.isArray(events) || !events.length) {
      auditList.innerHTML = '<p class="modules-muted">暂无审计记录</p>';
      return;
    }
    events.slice(0, 30).forEach((event) => {
      const li = document.createElement("li");
      li.className = "settings-audit-row";
      li.textContent = `${formatTime(event.at, true)} · ${event.principal_id} · ${event.action} · ${event.outcome}`;
      auditList.append(li);
    });
  }

  function renderDisplays(displays) {
    if (!displaysList) return;
    displaysList.replaceChildren();
    if (!Array.isArray(displays) || !displays.length) {
      displaysList.innerHTML = '<p class="modules-muted">暂无已检测或已配置的显示器</p>';
      return;
    }
    displays.forEach((display) => {
      const row = document.createElement("div");
      row.className = "settings-row settings-display-row";
      const meta = [];
      if (display.primary) meta.push("主屏");
      if (display.width && display.height) meta.push(`${display.width}×${display.height}`);
      if (display.scale_factor_pct) meta.push(`${display.scale_factor_pct}%`);
      row.innerHTML = `
        <div class="settings-row-copy">
          <strong>${esc(display.display_id)}</strong>
          <span>${esc(meta.join(" · ") || "已保存策略")}</span>
        </div>
        <div class="settings-display-controls">
          <label class="settings-checkbox"><input type="checkbox" data-role="enabled"${display.enabled ? " checked" : ""}>启用</label>
          <select data-role="cadence" aria-label="采样模式">
            <option value="auto"${display.cadence === "auto" ? " selected" : ""}>自动</option>
            <option value="on_change"${display.cadence === "on_change" ? " selected" : ""}>仅变化</option>
            <option value="interval"${display.cadence === "interval" ? " selected" : ""}>固定间隔</option>
          </select>
          <input type="number" data-role="interval" min="5" max="3600" value="${esc(String(display.interval_secs ?? 60))}" aria-label="间隔秒数">
          <button class="text-button" type="button" data-action="save-display">保存</button>
        </div>`;
      const cadenceEl = row.querySelector('[data-role="cadence"]');
      const intervalEl = row.querySelector('[data-role="interval"]');
      const syncIntervalVisibility = () => {
        intervalEl.disabled = cadenceEl.value !== "interval";
      };
      syncIntervalVisibility();
      cadenceEl.addEventListener("change", syncIntervalVisibility);
      row.querySelector('[data-action="save-display"]').addEventListener("click", () => {
        const enabledEl = row.querySelector('[data-role="enabled"]');
        const payload = {
          display_id: display.display_id,
          enabled: Boolean(enabledEl.checked),
          cadence: cadenceEl.value,
          interval_secs: cadenceEl.value === "interval" ? Number(intervalEl.value) : null,
        };
        void saveDisplayPolicy(payload);
      });
      displaysList.append(row);
    });
  }

  async function saveDisplayPolicy(payload) {
    if (busy) return;
    setBusy(true);
    try {
      const displays = await api("/api/settings/displays", { method: "POST", body: payload });
      if (snapshot) snapshot.displays = displays;
      renderDisplays(displays);
      toast(`显示器策略已更新：${payload.display_id}`);
    } catch (error) {
      toast(error.message, true);
    } finally {
      setBusy(false);
    }
  }

  function renderTemplates(templates) {
    if (!templatesBar) return;
    templatesBar.replaceChildren();
    if (!Array.isArray(templates) || !templates.length) return;
    templates.forEach((tpl) => {
      const btn = document.createElement("button");
      btn.className = "text-button";
      btn.type = "button";
      btn.title = tpl.description || tpl.name;
      btn.textContent = `导入：${tpl.name} (${tpl.rule_count})`;
      btn.addEventListener("click", () => {
        void mutatePrivacy({ action: "apply_template", template_id: tpl.id });
      });
      templatesBar.append(btn);
    });
  }

  function renderAgentSources(sources) {
    if (!agentsList) return;
    agentsList.replaceChildren();
    if (!Array.isArray(sources) || !sources.length) {
      agentsList.innerHTML = '<p class="modules-muted">暂无可配置的 Agent 数据源</p>';
      return;
    }
    sources.forEach((entry) => {
      const row = document.createElement("div");
      row.className = "settings-row settings-display-row";
      const label = AGENT_LABEL[entry.source] || entry.source;
      const statusText = entry.managed_by_env
        ? "由环境变量托管"
        : entry.configured
          ? `已授权只读${entry.path_name ? ` · ${entry.path_name}` : ""}`
          : "未授权 / 已关闭";
      row.innerHTML = `
        <div class="settings-row-copy">
          <strong>${esc(label)}</strong>
          <span>${esc(statusText)}</span>
        </div>
        <div class="settings-display-controls">
          <label class="settings-checkbox"><input type="checkbox" data-role="enabled"${entry.enabled ? " checked" : ""}${entry.managed_by_env ? " disabled" : ""}>启用</label>
          <input type="text" data-role="path" maxlength="1024" placeholder="填写本地目录或文件" aria-label="${esc(label)} 路径"${entry.managed_by_env ? " disabled" : ""}>
          <button class="text-button" type="button" data-action="save-agent"${entry.managed_by_env ? " disabled" : ""}>保存</button>
        </div>`;
      if (!entry.managed_by_env) {
        row.querySelector('[data-action="save-agent"]').addEventListener("click", () => {
          const enabled = Boolean(row.querySelector('[data-role="enabled"]').checked);
          const rawPath = row.querySelector('[data-role="path"]').value.trim();
          void saveAgentSource({
            source: entry.source,
            enabled,
            path: rawPath || null,
          });
        });
      }
      agentsList.append(row);
    });
  }

  function renderAiProvider(ai) {
    if (!aiStatus || !aiForm) return;
    const info = ai || { enabled: false, source: "none", managed_by_env: false, arg_count: 0 };
    const statusLabel = info.managed_by_env
      ? `由环境变量托管（${info.enabled ? "已启用" : "已停用"}）`
      : info.enabled
        ? `已启用${info.program_name ? ` · ${info.program_name}` : ""} · ${info.arg_count} 个参数`
        : "未启用（AI 不会自动调用）";
    aiStatus.textContent = `当前状态：${statusLabel}`;
    aiEnabledInput.checked = Boolean(info.enabled);
    aiEnabledInput.disabled = Boolean(info.managed_by_env);
    aiProgramInput.disabled = Boolean(info.managed_by_env);
    aiArgsInput.disabled = Boolean(info.managed_by_env);
    aiSaveButton.disabled = Boolean(info.managed_by_env);
    aiProgramInput.value = "";
    aiArgsInput.value = "";
  }

  async function saveAgentSource(payload) {
    if (busy) return;
    setBusy(true);
    try {
      const updated = await api("/api/settings/agent-sources", { method: "POST", body: payload });
      if (snapshot) snapshot.agent_sources = updated;
      renderAgentSources(updated);
      toast(`Agent 授权已更新：${AGENT_LABEL[payload.source] || payload.source}`);
    } catch (error) {
      toast(error.message, true);
    } finally {
      setBusy(false);
    }
  }

  async function saveAiProvider(event) {
    event.preventDefault();
    if (busy) return;
    const enabled = Boolean(aiEnabledInput.checked);
    const program = aiProgramInput.value.trim();
    const rawArgs = aiArgsInput.value.trim();
    let args = [];
    if (rawArgs) {
      try {
        const parsed = JSON.parse(rawArgs);
        if (!Array.isArray(parsed) || parsed.some((item) => typeof item !== "string")) {
          toast("参数必须是字符串 JSON 数组", true);
          return;
        }
        args = parsed;
      } catch {
        toast("参数 JSON 格式无效", true);
        return;
      }
    }
    setBusy(true);
    try {
      const updated = await api("/api/settings/ai-provider", {
        method: "POST",
        body: { enabled, program: program || null, args },
      });
      if (snapshot) snapshot.ai_provider = updated;
      renderAiProvider(updated);
      toast(enabled ? "按需 AI Provider 已保存" : "按需 AI Provider 已关闭");
    } catch (error) {
      toast(error.message, true);
    } finally {
      setBusy(false);
    }
  }

  function renderSnapshot(data) {
    snapshot = data;
    if (!data) return;
    const prefs = data.preferences || {};
    retentionInput.value = prefs.retention_days ?? 30;
    quotaInput.value = prefs.monthly_storage_budget_mb ?? 5000;
    autostartInput.checked = Boolean(prefs.autostart_enabled);
    hotkeyInput.value = prefs.quick_search_hotkey || "Ctrl+Alt+K";
    officeSuiteSelect.value = prefs.office_suite_preference || "auto";
    renderTemplates(data.privacy_templates || []);
    renderPrivacyRules(data.privacy_rules || []);
    renderStorage(data.storage);
    renderDisplays(data.displays || []);
    renderAgentSources(data.agent_sources || []);
    renderAiProvider(data.ai_provider);
    renderGrants(data.grants || []);
    renderAudit(data.recent_audit || []);
  }

  async function loadSettings() {
    if (busy) return;
    setBusy(true);
    try {
      const data = await api("/api/settings");
      renderSnapshot(data);
    } catch (error) {
      toast(error.message, true);
    } finally {
      setBusy(false);
    }
  }

  async function mutatePrivacy(mutation) {
    if (busy) return;
    setBusy(true);
    try {
      const rules = await api("/api/settings/privacy-rules", { method: "POST", body: mutation });
      if (snapshot) snapshot.privacy_rules = rules;
      renderPrivacyRules(rules);
      toast("隐私排除规则已保存并热生效");
    } catch (error) {
      toast(error.message, true);
    } finally {
      setBusy(false);
    }
  }

  async function savePreferences(event) {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    try {
      const body = {
        retention_days: Number(retentionInput.value),
        monthly_storage_budget_mb: Number(quotaInput.value),
        autostart_enabled: Boolean(autostartInput.checked),
        quick_search_hotkey: hotkeyInput.value.trim(),
        office_suite_preference: officeSuiteSelect.value,
      };
      const saved = await api("/api/settings/preferences", { method: "POST", body });
      if (snapshot) snapshot.preferences = saved;
      toast("系统偏好与存储配额已保存");
      setBusy(false);
      await loadSettings();
    } catch (error) {
      toast(error.message, true);
      setBusy(false);
    }
  }

  async function purgeStorage() {
    if (busy) return;
    setBusy(true);
    try {
      const result = await api("/api/settings/storage/purge", { method: "POST", body: {} });
      renderStorage(result.storage);
      toast(`已清理 ${result.deleted.observations + result.deleted.visual_evidence} 条过期记录`);
    } catch (error) {
      toast(error.message, true);
    } finally {
      setBusy(false);
    }
  }

  async function revokeGrant(principalId) {
    if (busy) return;
    setBusy(true);
    try {
      const grants = await api("/api/settings/grants/revoke", {
        method: "POST",
        body: { principal_id: principalId },
      });
      renderGrants(grants);
      toast(`已吊销授权：${principalId}`);
    } catch (error) {
      toast(error.message, true);
    } finally {
      setBusy(false);
    }
  }

  function openPanel() {
    panel.hidden = false;
    document.body.classList.add("modules-open");
    void loadSettings();
    closeButton.focus();
  }

  function closePanel() {
    panel.hidden = true;
    document.body.classList.remove("modules-open");
    trigger.focus();
  }

  document.addEventListener("DOMContentLoaded", () => {
    panel = $("settings-panel");
    trigger = $("open-settings");
    if (!panel || !trigger) return;
    closeButton = $("close-settings");
    refreshButton = $("refresh-settings");
    privacyList = $("settings-privacy-list");
    privacyForm = $("settings-privacy-form");
    ruleKind = $("settings-rule-kind");
    rulePattern = $("settings-rule-pattern");
    resetPrivacyButton = $("settings-privacy-reset");
    retentionInput = $("settings-retention-days");
    quotaInput = $("settings-quota-mb");
    storageUsage = $("settings-storage-usage");
    purgeButton = $("settings-purge-storage");
    autostartInput = $("settings-autostart");
    hotkeyInput = $("settings-hotkey");
    officeSuiteSelect = $("settings-office-suite");
    prefsForm = $("settings-preferences-form");
    displaysList = $("settings-displays-list");
    templatesBar = $("settings-privacy-templates");
    agentsList = $("settings-agents-list");
    aiStatus = $("settings-ai-status");
    aiForm = $("settings-ai-form");
    aiEnabledInput = $("settings-ai-enabled");
    aiProgramInput = $("settings-ai-program");
    aiArgsInput = $("settings-ai-args");
    aiSaveButton = $("settings-ai-save");
    grantsList = $("settings-grants-list");
    auditList = $("settings-audit-list");

    trigger.addEventListener("click", openPanel);
    closeButton.addEventListener("click", closePanel);
    refreshButton.addEventListener("click", () => void loadSettings());
    resetPrivacyButton.addEventListener("click", () => void mutatePrivacy({ action: "reset_defaults" }));
    purgeButton.addEventListener("click", () => void purgeStorage());
    prefsForm.addEventListener("submit", (event) => void savePreferences(event));
    if (aiForm) aiForm.addEventListener("submit", (event) => void saveAiProvider(event));
    privacyForm.addEventListener("submit", (event) => {
      event.preventDefault();
      const pattern = rulePattern.value.trim();
      if (!pattern) return;
      const ruleId = `custom-${Date.now().toString(36)}`;
      void mutatePrivacy({
        action: "add",
        rule: {
          id: ruleId,
          kind: ruleKind.value,
          pattern,
          enabled: true,
          builtin: false,
        },
      }).then(() => {
        rulePattern.value = "";
      });
    });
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
