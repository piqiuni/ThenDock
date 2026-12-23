"use strict";

(() => {
  const input = document.getElementById("quick-input");
  const status = document.getElementById("quick-status");
  const results = document.getElementById("quick-results");
  const session = window.__THENDOCK_SESSION__;
  let hits = [];
  let selected = 0;
  let timer = null;
  let sequence = 0;
  let controller = null;

  function headers() {
    if (!session?.bearer_token || !session?.csrf_token) return {};
    return {
      Authorization: `Bearer ${session.bearer_token}`,
      "x-thendock-csrf": session.csrf_token,
    };
  }

  function targetFor(hit) {
    return hit.kind === "visual_evidence"
      ? { kind: "visual_evidence", evidence_id: hit.id }
      : { kind: "observation", observation_id: hit.id };
  }

  function choose(index, openMain) {
    const hit = hits[index];
    if (!hit) return;
    selected = index;
    render();
    if (openMain && typeof window.ipc?.postMessage === "function") {
      window.ipc.postMessage(JSON.stringify(targetFor(hit)));
    }
  }

  function render() {
    results.replaceChildren();
    hits.forEach((hit, index) => {
      const item = document.createElement("li");
      item.setAttribute("role", "presentation");
      const button = document.createElement("button");
      button.type = "button";
      button.className = "quick-hit";
      button.id = `quick-hit-${index}`;
      button.setAttribute("role", "option");
      button.setAttribute("aria-selected", String(index === selected));
      button.tabIndex = -1;
      const copy = document.createElement("span");
      copy.className = "quick-hit-copy";
      const title = document.createElement("strong");
      title.textContent = hit.title || hit.objectId || hit.id;
      const meta = document.createElement("span");
      meta.textContent = [hit.source, hit.snippet].filter(Boolean).join(" · ");
      copy.append(title, meta);
      const indexNode = document.createElement("span");
      indexNode.className = "quick-hit-index";
      indexNode.textContent = String(index + 1).padStart(2, "0");
      const kind = document.createElement("span");
      kind.className = "quick-hit-kind";
      kind.textContent = hit.kind === "visual_evidence" ? "画面" : "观测";
      button.append(indexNode, copy, kind);
      button.addEventListener("mousemove", () => {
        if (selected !== index) {
          selected = index;
          render();
        }
      });
      button.addEventListener("click", () => choose(index, true));
      item.append(button);
      results.append(item);
    });
    input.setAttribute("aria-activedescendant", hits.length ? `quick-hit-${selected}` : "");
    results.querySelector(`#quick-hit-${selected}`)?.scrollIntoView({ block: "nearest" });
  }

  function normalize(result) {
    const observations = (result.observations || []).map((hit) => {
      const observation = hit.observation || {};
      return {
        kind: "observation",
        id: observation.id,
        objectId: observation.object_id,
        title: observation.title,
        source: [observation.app, observation.project].filter(Boolean).join(" · ") || observation.source?.adapter || "",
        snippet: hit.snippet || observation.searchable_text || "",
      };
    });
    const evidence = (result.visual_evidence || []).map((hit) => {
      const visual = hit.evidence || {};
      return {
        kind: "visual_evidence",
        id: visual.id,
        objectId: visual.display_id,
        title: `屏幕证据 · ${visual.display_id || visual.id}`,
        source: "屏幕证据",
        snippet: hit.snippet || visual.ocr_text || "",
      };
    });
    return [...observations, ...evidence].filter((hit) => typeof hit.id === "string" && hit.id);
  }

  async function search() {
    const term = input.value.trim();
    if (!term) {
      controller?.abort();
      hits = [];
      selected = 0;
      status.textContent = "输入内容开始检索";
      render();
      return;
    }
    const current = ++sequence;
    controller?.abort();
    controller = new AbortController();
    status.textContent = "正在检索…";
    try {
      const params = new URLSearchParams({ q: term, limit: "20" });
      const response = await fetch(`/api/quick-search?${params}`, {
        headers: headers(),
        cache: "no-store",
        signal: controller.signal,
      });
      if (!response.ok) throw new Error(response.status === 401 || response.status === 403 ? "搜索授权已被拒绝" : "搜索暂时不可用");
      const payload = await response.json();
      if (current !== sequence) return;
      hits = normalize(payload);
      selected = 0;
      status.textContent = hits.length ? `${hits.length} 条结果` : "没有匹配结果";
      render();
    } catch (error) {
      if (error?.name === "AbortError" || current !== sequence) return;
      hits = [];
      selected = 0;
      status.textContent = error.message || "搜索暂时不可用";
      render();
    }
  }

  input.addEventListener("input", () => {
    clearTimeout(timer);
    timer = setTimeout(search, 120);
  });
  input.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (hits.length) choose((selected + 1) % hits.length, false);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      if (hits.length) choose((selected - 1 + hits.length) % hits.length, false);
    } else if (event.key === "Enter") {
      event.preventDefault();
      choose(selected, true);
    }
  });
  window.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      window.ipc?.postMessage("close-quick-search");
    }
  });
  window.addEventListener("DOMContentLoaded", () => {
    input.focus();
    input.select();
  });
})();
