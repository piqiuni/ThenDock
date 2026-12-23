"use strict";

(() => {
  function timelineItems() {
    const lanes = state.timeline?.lanes || [];
    return lanes.flatMap((lane) => lane.items || []);
  }

  async function navigateToTarget(target) {
    if (!target || typeof target !== "object") return;
    const expectedKind = target.kind === "visual_evidence" ? "visual_evidence" : "observation";
    const expectedId = expectedKind === "visual_evidence" ? target.evidence_id : target.observation_id;
    if (typeof expectedId !== "string" || !expectedId) return;
    const find = () => timelineItems().find((item) =>
      item.kind === expectedKind && (item.id === expectedId || item.evidence_id === expectedId));
    let item = find();
    if (!item) {
      await loadTimeline();
      item = find();
    }
    if (!item) {
      toast("快捷搜索结果不在当前时间范围，请调整筛选后重试", true);
      return;
    }
    selectItem(item, expectedKind === "visual_evidence");
    const node = document.querySelector(
      `.timeline-event[data-id="${CSS.escape(item.id)}"][data-kind="${CSS.escape(item.kind)}"]`
    );
    node?.scrollIntoView({ block: "center", inline: "nearest" });
    if (expectedKind === "observation") toast("已定位快捷搜索结果");
  }

  window.addEventListener("thendock:navigate", (event) => {
    window.__THENDOCK_PENDING_TARGET__ = null;
    navigateToTarget(event.detail).catch((error) => toast(error.message, true));
  });
  window.addEventListener("DOMContentLoaded", () => {
    const pending = window.__THENDOCK_PENDING_TARGET__;
    if (pending) {
      window.__THENDOCK_PENDING_TARGET__ = null;
      navigateToTarget(pending).catch((error) => toast(error.message, true));
    }
  });
})();
