pub(crate) const SCHEMA_VERSION: i64 = 1;
pub(crate) const SUPPORTED_SCENE_SCHEMA_VERSION: u32 = 1;

pub(crate) const SCHEMA_SQL: &str = r#"
CREATE TABLE observations (
    id TEXT PRIMARY KEY NOT NULL,
    device_id TEXT NOT NULL,
    source_kind TEXT NOT NULL,
    source_adapter TEXT NOT NULL,
    observed_sec INTEGER NOT NULL,
    observed_nsec INTEGER NOT NULL,
    app_key TEXT,
    project_key TEXT,
    data_json TEXT NOT NULL
);
CREATE INDEX observations_time_idx ON observations(observed_sec, observed_nsec);
CREATE INDEX observations_source_time_idx
    ON observations(source_kind, source_adapter, observed_sec DESC, observed_nsec DESC);
CREATE INDEX observations_device_time_idx
    ON observations(device_id, observed_sec DESC, observed_nsec DESC);
CREATE INDEX observations_app_idx ON observations(app_key);
CREATE INDEX observations_project_idx ON observations(project_key);

CREATE TABLE workspace_snapshots (
    id TEXT PRIMARY KEY NOT NULL,
    device_id TEXT NOT NULL,
    observed_sec INTEGER NOT NULL,
    observed_nsec INTEGER NOT NULL,
    data_json TEXT NOT NULL
);
CREATE INDEX workspace_snapshots_device_time_idx
    ON workspace_snapshots(device_id, observed_sec DESC, observed_nsec DESC);

CREATE TABLE visual_evidence (
    id TEXT PRIMARY KEY NOT NULL,
    device_id TEXT NOT NULL,
    display_id TEXT NOT NULL,
    captured_sec INTEGER NOT NULL,
    captured_nsec INTEGER NOT NULL,
    data_json TEXT NOT NULL
);
CREATE INDEX visual_evidence_device_display_time_idx
    ON visual_evidence(device_id, display_id, captured_sec DESC, captured_nsec DESC);

CREATE TABLE gaps (
    id TEXT PRIMARY KEY NOT NULL,
    device_id TEXT,
    start_sec INTEGER NOT NULL,
    start_nsec INTEGER NOT NULL,
    end_sec INTEGER NOT NULL,
    end_nsec INTEGER NOT NULL,
    data_json TEXT NOT NULL
);
CREATE INDEX gaps_interval_idx ON gaps(start_sec, start_nsec, end_sec, end_nsec);
CREATE INDEX gaps_device_idx ON gaps(device_id);

CREATE TABLE observation_search_index (
    observation_id TEXT PRIMARY KEY NOT NULL
        REFERENCES observations(id) ON DELETE CASCADE,
    normalized_text TEXT NOT NULL
);
CREATE TABLE visual_search_index (
    visual_evidence_id TEXT PRIMARY KEY NOT NULL
        REFERENCES visual_evidence(id) ON DELETE CASCADE,
    normalized_ocr TEXT NOT NULL
);
"#;
