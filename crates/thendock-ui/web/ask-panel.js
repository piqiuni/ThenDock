"use strict";

(() => {
  const STATUS_COPY = {
    answered: "已由显式配置的 AI Provider 基于最小历史片段生成回答。",
    offline: "AI Provider 未启用或离线，已回落到本地授权检索片段。",
    no_local_evidence: "当前筛选与授权范围内没有匹配的历史证据。",
    failed: "AI Provider 请求失败，已保留本地命中片段供核对。",
  };

  let nodes = null;
  let open = false;
  let submitting = false;
  let lastFocus = null;

  function showPanel(visible) {
    open = visible;
    nodes.scrim.hidden = !visible;
    nodes.panel.hidden = !visible;
    nodes.openButton.setAttribute("aria-expanded", String(visible));
    if (visible) {
      lastFocus = document.activeElement;
      nodes.question.focus();
    } else if (lastFocus && typeof lastFocus.focus === "function") {
      lastFocus.focus();
      lastFocus = null;
    }
  }

  function renderStatus(text, tone) {
    nodes.status.hidden = !text;
    nodes.status.textContent = text || "";
    nodes.status.className = `restore-alert${tone ? ` ${tone}` : ""}`;
  }

  function renderEvidenceList(container, section, items, kindLabel) {
    container.replaceChildren();
    if (!Array.isArray(items) || !items.length) {
      section.hidden = true;
      return;
    }
    section.hidden = false;
    items.forEach((entry) => {
      const li = document.createElement("li");
      li.className = "ask-list-item";
      const button = document.createElement("button");
      button.type = "button";
      button.className = "ask-citation";
      const id = entry.evidence_id;
      const isVisual = entry.evidence_kind === "visual_evidence";
      const title = entry.title || `${kindLabel} · ${id}`;
      const meta = `${formatTime(entry.observed_at, true)} · ${sourceName(entry.source)}`;
      button.innerHTML = `<strong>${esc(title)}</strong><span>${esc(meta)}</span>${entry.text ? `<small>${esc(entry.text)}</small>` : ""}`;
      button.addEventListener("click", () => {
        if (typeof window.focusItemById === "function") {
          window.focusItemById(isVisual ? "visual_evidence" : "observation", id, entry);
        }
        showPanel(false);
      });
      li.append(button);
      container.append(li);
    });
  }

  async function submitQuestion(event) {
    event.preventDefault();
    if (submitting) return;
    const question = nodes.question.value.trim();
    if (!question) {
      renderStatus("请输入问题后再提交。", "error");
      nodes.question.focus();
      return;
    }
    submitting = true;
    nodes.submit.disabled = true;
    nodes.answerSection.hidden = true;
    nodes.citationsSection.hidden = true;
    nodes.localSection.hidden = true;
    renderStatus("正在检索授权片段…", "");
    try {
      const result = await api("/api/ask", {
        method: "POST",
        body: {
          question,
          source: $("source-filter")?.value || undefined,
          app: $("app-filter")?.value || undefined,
          project: $("project-filter")?.value || undefined,
        },
      });
      const tone = result.status === "answered" ? "success" : result.status === "failed" ? "error" : "";
      renderStatus(STATUS_COPY[result.status] || `状态：${result.status}`, tone);
      if (result.answer) {
        nodes.answer.textContent = result.answer;
        nodes.answerSection.hidden = false;
      }
      renderEvidenceList(nodes.citations, nodes.citationsSection, result.citations, "引用");
      renderEvidenceList(nodes.localResults, nodes.localSection, result.local_results, "本地证据");
    } catch (error) {
      renderStatus(`无法完成提问：${error?.message || "请求失败"}`, "error");
    } finally {
      submitting = false;
      nodes.submit.disabled = false;
    }
  }

  function initAskPanel() {
    const ids = [
      "open-ask-panel", "ask-scrim", "ask-panel", "ask-close",
      "ask-form", "ask-question", "ask-submit", "ask-status",
      "ask-answer-section", "ask-answer", "ask-citations-section",
      "ask-citations", "ask-local-section", "ask-local-results",
    ];
    const found = Object.fromEntries(ids.map((id) => [id, document.getElementById(id)]));
    if (ids.some((id) => !found[id])) return;
    nodes = {
      openButton: found["open-ask-panel"],
      scrim: found["ask-scrim"],
      panel: found["ask-panel"],
      close: found["ask-close"],
      form: found["ask-form"],
      question: found["ask-question"],
      submit: found["ask-submit"],
      status: found["ask-status"],
      answerSection: found["ask-answer-section"],
      answer: found["ask-answer"],
      citationsSection: found["ask-citations-section"],
      citations: found["ask-citations"],
      localSection: found["ask-local-section"],
      localResults: found["ask-local-results"],
    };
    nodes.openButton.addEventListener("click", () => showPanel(true));
    nodes.close.addEventListener("click", () => showPanel(false));
    nodes.scrim.addEventListener("click", () => showPanel(false));
    nodes.form.addEventListener("submit", submitQuestion);
    document.addEventListener("keydown", (event) => {
      if (open && event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        showPanel(false);
      }
    }, true);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", initAskPanel, { once: true });
  } else {
    initAskPanel();
  }
})();
