use chrono::{DateTime, Utc};
use thendock_core::{
    CapabilitySupport, ContextResult, DeleteReport, Gap, ImportReport, ObservationHit, SearchHit,
    SearchResult, StoreStats, VisualEvidence, VisualEvidenceHit, VisualSearchHit, WindowSnapshot,
};

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

fn delta(seconds: i64) -> String {
    format!("{seconds}s before query")
}

fn or_unknown(value: Option<&str>) -> &str {
    value
        .filter(|text| !text.trim().is_empty())
        .unwrap_or("<unknown>")
}

fn has_value(value: Option<&str>) -> bool {
    value.is_some_and(|text| !text.trim().is_empty())
}

fn capability(value: CapabilitySupport) -> &'static str {
    match value {
        CapabilitySupport::Supported => "supported",
        CapabilitySupport::Partial => "partial",
        CapabilitySupport::ViewOnly => "view_only",
        CapabilitySupport::Unsupported => "unsupported",
        CapabilitySupport::Unknown => "unknown",
    }
}

pub(crate) fn import_report(report: &ImportReport) {
    println!("Imported scene:");
    println!("  observations: {}", report.observations_inserted);
    println!("  snapshots: {}", report.snapshots_inserted);
    println!("  visual evidence: {}", report.visual_evidence_inserted);
    println!("  gaps: {}", report.gaps_inserted);
    println!("  duplicates skipped: {}", report.duplicates_skipped);
}

pub(crate) fn stats(stats: &StoreStats) {
    println!("Record counts:");
    println!("  observations: {}", stats.observations);
    println!("  snapshots: {}", stats.snapshots);
    println!("  visual evidence: {}", stats.visual_evidence);
    println!("  gaps: {}", stats.gaps);
}

pub(crate) fn delete(report: &DeleteReport) {
    println!("Deleted records:");
    println!("  observations: {}", report.observations);
    println!("  snapshots: {}", report.snapshots);
    println!("  visual evidence: {}", report.visual_evidence);
    println!("  gaps: {}", report.gaps);
    println!("  derived index/OCR rows: {}", report.derived_items);
    println!("  cancelled tasks: {}", report.cancelled_tasks);
}

pub(crate) fn context(result: &ContextResult) {
    println!("Context at {}", timestamp(result.query_at));
    println!("Observations ({}):", result.observations.len());
    if result.observations.is_empty() {
        println!("  none; observed fields are unknown, not inferred");
    }
    for hit in &result.observations {
        observation_hit(hit);
    }

    println!("Snapshots ({}):", result.snapshots.len());
    if result.snapshots.is_empty() {
        println!("  none; workspace layout is unknown at this time");
    }
    for hit in &result.snapshots {
        snapshot_hit(hit);
    }

    println!("Visual evidence ({}):", result.visual_evidence.len());
    if result.visual_evidence.is_empty() {
        println!("  none; screen pixels are unknown at this time");
    }
    for hit in &result.visual_evidence {
        visual_hit(hit);
    }

    println!(
        "Gaps overlapping the 24 hours ending at query time ({}):",
        result.gaps.len()
    );
    if result.gaps.is_empty() {
        println!("  none recorded (not proof that capture was continuous)");
    }
    for gap in &result.gaps {
        gap_line(gap);
    }

    if result.missing_sources.is_empty() {
        println!("Missing sources: none");
    } else {
        let names = result
            .missing_sources
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        println!("Missing sources: {names} (no authorized evidence at or before query)");
    }
}

fn observation_hit(hit: &ObservationHit) {
    let observation = &hit.observation;
    println!(
        "  - {} | observed {} | delta: {} | source={}/{} | device={} | object={}",
        observation.id,
        timestamp(observation.observed_at),
        delta(hit.delta_seconds),
        observation.source.kind,
        observation.source.adapter,
        observation.device_id,
        observation.object_id,
    );
    println!(
        "    title={} | app={} | project={} | uri={}",
        or_unknown(observation.title.as_deref()),
        or_unknown(observation.app.as_deref()),
        or_unknown(observation.project.as_deref()),
        or_unknown(observation.uri.as_deref()),
    );
    println!(
        "    capabilities: record={} search={} reopen={} locate={} | version={}",
        capability(observation.capabilities.record),
        capability(observation.capabilities.search),
        capability(observation.capabilities.reopen),
        capability(observation.capabilities.locate),
        observation
            .version
            .as_ref()
            .map(|version| format!("{}:{}", version.kind, version.value))
            .unwrap_or_else(|| "<unknown>".to_owned()),
    );
    if let Some(restore) = &observation.restore {
        println!(
            "    restore entry: kind={} value={} app={} profile={} window={} workspace_root={}",
            restore.kind,
            restore.value,
            or_unknown(restore.app.as_deref()),
            or_unknown(restore.profile.as_deref()),
            or_unknown(restore.window_id.as_deref()),
            or_unknown(restore.workspace_root.as_deref()),
        );
    } else {
        println!("    restore entry: <unknown/not available>");
    }
    if let Some(git) = &observation.git {
        println!(
            "    git evidence: repository={} branch={} worktree={} commit={}",
            or_unknown(git.repository.as_deref()),
            or_unknown(git.branch.as_deref()),
            or_unknown(git.worktree.as_deref()),
            or_unknown(git.commit.as_deref()),
        );
    }
    let mut unknown = Vec::new();
    if !has_value(observation.title.as_deref()) {
        unknown.push("title");
    }
    if !has_value(observation.app.as_deref()) {
        unknown.push("app");
    }
    if !has_value(observation.project.as_deref()) {
        unknown.push("project");
    }
    if !has_value(observation.uri.as_deref()) {
        unknown.push("uri");
    }
    if observation.version.is_none() {
        unknown.push("version");
    }
    if observation.git.is_none() {
        unknown.push("git");
    }
    if observation.restore.is_none() {
        unknown.push("restore");
    }
    println!(
        "    unknown fields: {}",
        if unknown.is_empty() {
            "none".to_owned()
        } else {
            unknown.join(", ")
        }
    );
}

fn snapshot_hit(hit: &thendock_core::SnapshotHit) {
    let snapshot = &hit.snapshot;
    println!(
        "  - {} | observed {} | delta: {} | device={} | windows={} | displays={} | desktop={}",
        snapshot.id,
        timestamp(snapshot.observed_at),
        delta(hit.delta_seconds),
        snapshot.device_id,
        snapshot.windows.len(),
        snapshot.displays.len(),
        or_unknown(snapshot.virtual_desktop.as_deref()),
    );
    for window in &snapshot.windows {
        window_line(window);
    }
}

fn window_line(window: &WindowSnapshot) {
    println!(
        "    window: app={} title={} focused={} minimized={} visible={} stable_id={} restore={}",
        window.app,
        or_unknown(window.title.as_deref()),
        window.focused,
        window.minimized,
        window.visible,
        or_unknown(window.stable_id.as_deref()),
        window
            .restore
            .as_ref()
            .map(|restore| format!("{}:{}", restore.kind, restore.value))
            .unwrap_or_else(|| "<unknown>".to_owned()),
    );
}

fn visual_hit(hit: &VisualEvidenceHit) {
    visual_common(
        &hit.evidence,
        &format!(
            "captured {} | delta: {}",
            timestamp(hit.evidence.captured_at),
            delta(hit.delta_seconds)
        ),
    );
}

fn visual_common(evidence: &VisualEvidence, time_and_delta: &str) {
    println!(
        "  - {} | {} | device={} | display={} | blob={} | {}x{} {}",
        evidence.id,
        time_and_delta,
        evidence.device_id,
        evidence.display_id,
        evidence.blob_id,
        evidence.width,
        evidence.height,
        evidence.mime_type,
    );
    println!(
        "    content_hash={} | duplicate_of={} | related_observations={}",
        evidence.content_hash,
        or_unknown(evidence.duplicate_of.as_deref()),
        if evidence.related_observation_ids.is_empty() {
            "<none>".to_owned()
        } else {
            evidence.related_observation_ids.join(", ")
        },
    );
    match evidence.ocr_text.as_deref() {
        Some(text) if !text.trim().is_empty() => {
            println!(
                "    OCR text (derived, searchable): {}",
                truncate(text, 140)
            );
        }
        _ => {
            println!("    OCR: absent (OCR is off or was not captured; screen text not searchable)")
        }
    }
}

fn gap_line(gap: &Gap) {
    println!(
        "  - {} | {} .. {} | device={} | reason={:?} | detail={}",
        gap.id,
        timestamp(gap.start),
        timestamp(gap.end),
        or_unknown(gap.device_id.as_deref()),
        gap.reason,
        or_unknown(gap.detail.as_deref()),
    );
}

pub(crate) fn gaps(gaps: &[Gap], from: DateTime<Utc>, to: DateTime<Utc>) {
    println!(
        "Gaps overlapping {} .. {} ({}):",
        timestamp(from),
        timestamp(to),
        gaps.len()
    );
    if gaps.is_empty() {
        println!("  none recorded (absent rows do not prove continuous capture)");
    }
    for gap in gaps {
        gap_line(gap);
    }
}

pub(crate) fn search(result: &SearchResult) {
    let label = result
        .query
        .text
        .as_deref()
        .map(|text| format!(" for {:?}", text))
        .unwrap_or_default();
    println!(
        "Search results{}: observations={}, visual_evidence={}",
        label,
        result.observations.len(),
        result.visual_evidence.len(),
    );
    println!("Observations:");
    if result.observations.is_empty() {
        println!("  none matched the supplied filters");
    }
    for hit in &result.observations {
        search_hit(hit);
    }
    println!("Visual evidence:");
    if result.visual_evidence.is_empty() {
        if result.query.text.is_some() {
            println!("  none matched (only explicitly stored OCR text is searched; missing OCR is unknown)");
        } else {
            println!("  none matched the supplied filters");
        }
    }
    for hit in &result.visual_evidence {
        visual_search_hit(hit);
    }
}

fn search_hit(hit: &SearchHit) {
    let observation = &hit.observation;
    println!(
        "  - {} | observed {} | source={}/{} | app={} | project={} | object={}",
        observation.id,
        timestamp(observation.observed_at),
        observation.source.kind,
        observation.source.adapter,
        or_unknown(observation.app.as_deref()),
        or_unknown(observation.project.as_deref()),
        observation.object_id,
    );
    if !hit.matched_fields.is_empty() {
        println!("    matched_fields: {}", hit.matched_fields.join(", "));
    }
    if let Some(snippet) = &hit.snippet {
        println!("    snippet: {snippet}");
    }
}

fn visual_search_hit(hit: &VisualSearchHit) {
    visual_common(
        &hit.evidence,
        &format!(
            "captured {} | matched_field={}",
            timestamp(hit.evidence.captured_at),
            hit.matched_field
        ),
    );
    if let Some(snippet) = &hit.snippet {
        println!("    snippet: {snippet}");
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut output: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        output.push_str("...");
    }
    output
}
