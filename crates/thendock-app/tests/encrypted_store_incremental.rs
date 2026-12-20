use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use rusqlite::{params, Connection};
use serde_json::json;
use tempfile::tempdir;
use thendock_app::EncryptedSqliteContextStore;
use thendock_core::{
    BlobStore, Capabilities, ContextQuery, ContextStore, CoreError, CoreResult, DeleteFilter, Gap,
    GapReason, Observation, SearchQuery, SourceKind, SourceRef, StoreStats, SyntheticScene,
    TimeRange, Timestamp, VisualEvidence, WindowSnapshot, WorkspaceSnapshot,
};
use thendock_mcp::ContextCatalog;
use thendock_privacy::{FieldCipher, KeyProvider, MasterKey};
use thendock_store::SqliteContextStore;

const LEGACY_SCHEMA_VERSION: i64 = 1;
const SCHEMA_VERSION: i64 = 2;
const APPLICATION_ID: i64 = 0x5444_4B31;

struct FixedKeyProvider {
    key: MasterKey,
    unlocked: AtomicBool,
}

impl FixedKeyProvider {
    fn new(seed: u8) -> Arc<Self> {
        Self::with_key(MasterKey::from_bytes([seed; 32]), true)
    }

    fn with_key(key: MasterKey, unlocked: bool) -> Arc<Self> {
        Arc::new(Self {
            key,
            unlocked: AtomicBool::new(unlocked),
        })
    }

    fn unlock(&self) {
        self.unlocked.store(true, Ordering::SeqCst);
    }
}

impl KeyProvider for FixedKeyProvider {
    fn is_unlocked(&self) -> bool {
        self.unlocked.load(Ordering::SeqCst)
    }

    fn current_key(&self) -> CoreResult<MasterKey> {
        if self.is_unlocked() {
            Ok(self.key.clone())
        } else {
            Err(CoreError::PermissionDenied("key_locked".into()))
        }
    }

    fn lock(&self) {
        self.unlocked.store(false, Ordering::SeqCst);
    }
}

fn ts(offset_seconds: i64) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 18, 12, 0, 0)
        .single()
        .unwrap()
        + chrono::Duration::seconds(offset_seconds)
}

fn open_error(result: CoreResult<EncryptedSqliteContextStore>) -> CoreError {
    match result {
        Ok(_) => panic!("encrypted store unexpectedly opened"),
        Err(error) => error,
    }
}

fn observation(id: &str, second: i64, secret: &str) -> Observation {
    let observed_at = ts(second);
    Observation {
        id: id.into(),
        device_id: "device-synthetic-1".into(),
        source: SourceRef::new(SourceKind::Editor, "fixture-editor").with_version("1.0"),
        object_id: format!("object-{id}"),
        observed_at,
        recorded_at: observed_at,
        capabilities: Capabilities::all_supported(),
        title: Some(format!("Title {secret}")),
        app: Some("FixtureEditor".into()),
        project: Some("project-alpha".into()),
        uri: Some(format!("https://demo.example.test/{id}")),
        searchable_text: Some(format!("Body {secret}")),
        version: None,
        git: None,
        restore: None,
        payload: json!({"secret": secret}),
    }
}

fn snapshot(id: &str, second: i64) -> WorkspaceSnapshot {
    let observed_at = ts(second);
    WorkspaceSnapshot {
        id: id.into(),
        device_id: "device-synthetic-1".into(),
        observed_at,
        recorded_at: observed_at,
        windows: vec![WindowSnapshot {
            app: "DemoBrowser".into(),
            title: Some(format!("Synthetic {id}")),
            stable_id: Some(format!("stable-{id}")),
            pid: Some(42),
            focused: true,
            minimized: false,
            visible: true,
            bounds: None,
            virtual_desktop: Some("desktop-1".into()),
            restore: Some(thendock_core::RestoreTarget {
                kind: "url".into(),
                value: "https://demo.example.test/docs".into(),
                ..Default::default()
            }),
        }],
        virtual_desktop: Some("desktop-1".into()),
        displays: Vec::new(),
    }
}

fn visual(id: &str, second: i64, blob_id: &str, ocr: Option<&str>) -> VisualEvidence {
    let captured_at = ts(second);
    VisualEvidence {
        id: id.into(),
        device_id: "device-synthetic-1".into(),
        display_id: "display-1".into(),
        captured_at,
        recorded_at: captured_at,
        blob_id: blob_id.into(),
        content_hash: format!("sha256:{id}"),
        width: 1280,
        height: 720,
        mime_type: "image/png".into(),
        duplicate_of: None,
        ocr_text: ocr.map(str::to_owned),
        related_observation_ids: Vec::new(),
    }
}

fn gap(id: &str, start: i64, end: i64) -> Gap {
    Gap {
        id: id.into(),
        device_id: Some("device-synthetic-1".into()),
        start: ts(start),
        end: ts(end),
        reason: GapReason::Locked,
        detail: Some("synthetic gap".into()),
    }
}

fn read_envelopes(path: &Path) -> BTreeMap<(String, Vec<u8>), Vec<u8>> {
    let connection = Connection::open(path).unwrap();
    let mut statement = connection
        .prepare(
            "SELECT kind, object_key, envelope
             FROM encrypted_context_records",
        )
        .unwrap();
    statement
        .query_map([], |row| {
            Ok((
                (row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?),
                row.get::<_, Vec<u8>>(2)?,
            ))
        })
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

fn assert_bytes_absent(path: &Path, needles: &[&str]) {
    let bytes = std::fs::read(path).unwrap();
    for needle in needles {
        assert!(
            !bytes
                .windows(needle.len())
                .any(|window| window == needle.as_bytes()),
            "plaintext `{needle}` appeared in {}",
            path.display()
        );
    }
}

fn init_v1(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE encrypted_context_records (
                 row_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 kind TEXT NOT NULL,
                 envelope BLOB NOT NULL
             );",
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", LEGACY_SCHEMA_VERSION)
        .unwrap();
    connection
}

fn insert_v1<T: serde::Serialize>(
    connection: &Connection,
    cipher: &FieldCipher,
    kind: &str,
    value: &T,
) {
    let aad = format!("thendock:context:v1:{kind}");
    let envelope = cipher.encrypt_json(value, aad.as_bytes()).unwrap();
    connection
        .execute(
            "INSERT INTO encrypted_context_records (kind, envelope) VALUES (?1, ?2)",
            params![kind, envelope],
        )
        .unwrap();
}

fn legacy_rows(path: &Path) -> Vec<(i64, String, Vec<u8>)> {
    let connection = Connection::open(path).unwrap();
    let mut statement = connection
        .prepare(
            "SELECT row_id, kind, envelope
             FROM encrypted_context_records ORDER BY row_id",
        )
        .unwrap();
    statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
            ))
        })
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

fn table_exists(path: &Path, table: &str) -> bool {
    let connection = Connection::open(path).unwrap();
    connection
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1
             )",
            [table],
            |row| row.get(0),
        )
        .unwrap()
}

fn equivalence_scene() -> SyntheticScene {
    let mut cjk = observation("obs-cjk", 60, "cjk");
    cjk.title = Some("报错排查".into());
    cjk.app = Some("SyntheticCode".into());
    cjk.project = Some("project-alpha".into());
    cjk.uri = None;
    cjk.searchable_text = Some("运行检索 打开配置 报错".into());

    let mut file = observation("obs-file", 30, "file");
    file.title = Some("main.rs".into());
    file.app = Some("SyntheticCode".into());
    file.project = Some("project-alpha".into());
    file.uri = Some("synthetic://workspace/main.rs".into());
    file.searchable_text = None;

    let mut url = observation("obs-url", 90, "url");
    url.source = SourceRef::new(SourceKind::Browser, "demo-browser");
    url.title = Some("Docs issue".into());
    url.app = Some("DemoBrowser".into());
    url.project = Some("project-alpha".into());
    url.uri = Some("https://demo.example.test/docs?issue=2&view=compact".into());
    url.searchable_text = Some("报错 ERROR: E_DEMO (code 42)".into());

    let mut literal = observation("obs-literal", 45, "literal");
    literal.source = SourceRef::new(SourceKind::Terminal, "demo-shell");
    literal.title = None;
    literal.app = None;
    literal.project = None;
    literal.uri = None;
    literal.searchable_text = Some("100% ready_ok".into());
    literal.payload = json!({});

    let mut snap = snapshot("snap-web", 70);
    snap.windows[0].title = Some("Docs issue".into());

    let mut linked = visual("shot-ocr", 85, "blob-ocr", Some("画面中的报错与检索"));
    linked.related_observation_ids = vec!["obs-url".into()];
    let no_ocr = visual("shot-no-ocr", 95, "blob-no-ocr", None);
    let unlinked = visual("shot-unlinked", 100, "blob-unlinked", Some("报错 unlinked"));
    let mut global_gap = gap("gap-global", 50, 55);
    global_gap.device_id = None;
    let old_gap = gap("gap-old", 5000, 5010);

    SyntheticScene {
        schema_version: 1,
        observations: vec![cjk, file, url, literal],
        snapshots: vec![snap],
        visual_evidence: vec![linked, no_ocr, unlinked],
        gaps: vec![gap("gap-recent", 0, 20), global_gap, old_gap],
    }
}

#[test]
fn encrypted_store_matches_plain_store_queries_imports_and_deletes() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("equivalent.sqlite3");
    let provider = FixedKeyProvider::new(17);
    let encrypted = EncryptedSqliteContextStore::open(&path, provider, None).unwrap();
    let plain = SqliteContextStore::open_in_memory().unwrap();
    let scene = equivalence_scene();

    let first_encrypted = encrypted.import_scene(&scene).unwrap();
    let first_plain = plain.import_scene(&scene).unwrap();
    assert_eq!(first_encrypted, first_plain);
    assert_eq!(first_encrypted.observations_inserted, 4);
    assert_eq!(first_encrypted.visual_evidence_inserted, 3);
    let second_encrypted = encrypted.import_scene(&scene).unwrap();
    let second_plain = plain.import_scene(&scene).unwrap();
    assert_eq!(second_encrypted, second_plain);
    assert_eq!(second_encrypted.duplicates_skipped, 11);
    assert_eq!(encrypted.stats().unwrap(), plain.stats().unwrap());
    assert_eq!(
        encrypted.all_visual_evidence().unwrap(),
        plain.export_records().unwrap().visual_evidence
    );

    let mut duplicate = scene.observations[0].clone();
    duplicate.title = Some("duplicate rewrite attempt".into());
    assert!(!encrypted.insert_observation(&duplicate).unwrap());
    assert!(!plain.insert_observation(&duplicate).unwrap());
    assert_eq!(
        encrypted.get_observation("obs-cjk").unwrap(),
        Some(scene.observations[0].clone())
    );

    let mut contexts = vec![ContextQuery::at(ts(90)), ContextQuery::at(ts(55))];
    let mut filtered = ContextQuery::at(ts(120));
    filtered.device_id = Some("device-synthetic-1".into());
    contexts.push(filtered);
    let mut workspace = ContextQuery::at(ts(120));
    workspace.source = Some(SourceKind::Workspace);
    contexts.push(workspace);
    let mut screen = ContextQuery::at(ts(120));
    screen.source = Some(SourceKind::Screen);
    contexts.push(screen);
    for query in contexts {
        assert_eq!(
            encrypted.query_context(&query).unwrap(),
            plain.query_context(&query).unwrap(),
            "context query mismatch for {query:?}"
        );
    }

    let searches = vec![
        SearchQuery::default(),
        SearchQuery {
            text: Some("报错".into()),
            ..SearchQuery::default()
        },
        SearchQuery {
            text: Some("error: e_demo (code 42)".into()),
            ..SearchQuery::default()
        },
        SearchQuery {
            text: Some("报错".into()),
            app: Some("demobrowser".into()),
            project: Some("PROJECT-ALPHA".into()),
            ..SearchQuery::default()
        },
        SearchQuery {
            text: Some("报错".into()),
            from: Some(ts(60)),
            to: Some(ts(90)),
            ..SearchQuery::default()
        },
        SearchQuery {
            text: Some("报错".into()),
            source: Some(SourceKind::Browser),
            ..SearchQuery::default()
        },
        SearchQuery {
            text: Some("报错".into()),
            limit: Some(2),
            ..SearchQuery::default()
        },
    ];
    for query in searches {
        assert_eq!(
            encrypted.search(&query).unwrap(),
            plain.search(&query).unwrap(),
            "search mismatch for {query:?}"
        );
    }

    let range = TimeRange {
        from: ts(0),
        to: ts(120),
    };
    assert_eq!(
        encrypted.list_gaps(&range).unwrap(),
        plain.list_gaps(&range).unwrap()
    );
    let invalid = SearchQuery {
        from: Some(ts(60)),
        to: Some(ts(30)),
        ..SearchQuery::default()
    };
    assert!(encrypted.search(&invalid).is_err());
    assert!(plain.search(&invalid).is_err());

    let filter = DeleteFilter {
        from: Some(ts(30)),
        to: Some(ts(110)),
        app: Some("demobrowser".into()),
        website: Some("DEMO.EXAMPLE.TEST".into()),
        device_id: Some("device-synthetic-1".into()),
    };
    let encrypted_delete = encrypted.delete(&filter).unwrap();
    let plain_delete = plain.delete(&filter).unwrap();
    assert_eq!(encrypted_delete, plain_delete);
    assert_eq!(encrypted_delete.observations, 1);
    assert_eq!(encrypted_delete.snapshots, 1);
    assert_eq!(encrypted_delete.visual_evidence, 1);
    assert_eq!(encrypted_delete.derived_items, 2);
    assert_eq!(encrypted.stats().unwrap(), plain.stats().unwrap());
    assert_eq!(
        encrypted.search(&SearchQuery::default()).unwrap(),
        plain.search(&SearchQuery::default()).unwrap()
    );
    assert_eq!(
        encrypted.all_visual_evidence().unwrap(),
        plain.export_records().unwrap().visual_evidence
    );
    assert_eq!(
        encrypted.query_context(&ContextQuery::at(ts(120))).unwrap(),
        plain.query_context(&ContextQuery::at(ts(120))).unwrap()
    );

    let mut updated = scene.visual_evidence[1].clone();
    updated.ocr_text = Some("updated OCR".into());
    encrypted.upsert_visual_evidence(&updated).unwrap();
    assert_eq!(
        encrypted.get_visual_evidence("shot-no-ocr").unwrap(),
        Some(updated.clone())
    );
    assert_eq!(encrypted.stats().unwrap().visual_evidence, 2);
    assert!(encrypted
        .delete_visual_evidence_by_id("shot-no-ocr")
        .unwrap());
    assert_eq!(encrypted.get_visual_evidence("shot-no-ocr").unwrap(), None);
    assert_eq!(encrypted.stats().unwrap().visual_evidence, 1);

    let mut shared_id_gap = gap("obs-cjk", 200, 210);
    shared_id_gap.detail = Some("cross-kind shared id".into());
    assert!(encrypted.insert_gap(&shared_id_gap).unwrap());
    assert!(plain.insert_gap(&shared_id_gap).unwrap());
    let encrypted_stats = encrypted.stats().unwrap();
    let plain_stats = plain.stats().unwrap();
    assert_eq!(encrypted_stats.observations, plain_stats.observations);
    assert_eq!(encrypted_stats.snapshots, plain_stats.snapshots);
    assert_eq!(encrypted_stats.gaps, plain_stats.gaps);
    assert_eq!(
        encrypted.get_observation("obs-cjk").unwrap(),
        Some(scene.observations[0].clone())
    );
}

#[test]
fn visual_deletes_remove_blobs_only_after_the_last_reference() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("blob-cleanup.sqlite3");
    let provider = FixedKeyProvider::new(19);
    let blobs = Arc::new(TrackingBlobs::default());
    let blob_trait: Arc<dyn BlobStore> = blobs.clone();
    let store = EncryptedSqliteContextStore::open(&path, provider, Some(blob_trait)).unwrap();
    let first = visual("shot-1", 0, "blob-shared", None);
    let second = visual("shot-2", 10, "blob-shared", None);
    let third = visual("shot-3", 20, "blob-unique", Some("OCR to delete"));
    assert!(store.insert_visual_evidence(&first).unwrap());
    assert!(store.insert_visual_evidence(&second).unwrap());
    assert!(store.insert_visual_evidence(&third).unwrap());

    assert!(store.delete_visual_evidence_by_id("shot-1").unwrap());
    assert!(blobs.deleted.lock().unwrap().is_empty());
    assert!(store.delete_visual_evidence_by_id("shot-2").unwrap());
    assert_eq!(
        *blobs.deleted.lock().unwrap(),
        vec!["blob-shared", "blob-shared-thumb"]
    );

    let report = store
        .delete(&DeleteFilter {
            from: Some(ts(20)),
            to: Some(ts(20)),
            device_id: Some("device-synthetic-1".into()),
            ..DeleteFilter::default()
        })
        .unwrap();
    assert_eq!(report.visual_evidence, 1);
    assert_eq!(report.derived_items, 1);
    assert_eq!(
        *blobs.deleted.lock().unwrap(),
        vec![
            "blob-shared",
            "blob-shared-thumb",
            "blob-unique",
            "blob-unique-thumb"
        ]
    );
    assert!(!store.delete_visual_evidence_by_id("shot-3").unwrap());
    assert_eq!(blobs.deleted.lock().unwrap().len(), 4);

    let parent = visual("shot-parent", 30, "blob-parent", None);
    let collision = visual("shot-collision", 40, "blob-parent-thumb", None);
    assert!(store.insert_visual_evidence(&parent).unwrap());
    assert!(store.insert_visual_evidence(&collision).unwrap());
    assert!(store.delete_visual_evidence_by_id("shot-parent").unwrap());
    assert_eq!(
        *blobs.deleted.lock().unwrap(),
        vec![
            "blob-shared",
            "blob-shared-thumb",
            "blob-unique",
            "blob-unique-thumb",
            "blob-parent",
        ]
    );
    assert!(store
        .delete_visual_evidence_by_id("shot-collision")
        .unwrap());
    assert_eq!(
        *blobs.deleted.lock().unwrap(),
        vec![
            "blob-shared",
            "blob-shared-thumb",
            "blob-unique",
            "blob-unique-thumb",
            "blob-parent",
            "blob-parent-thumb",
            "blob-parent-thumb-thumb",
        ]
    );
}

fn large_scene(count: usize, prefix: &str) -> SyntheticScene {
    let observations = (0..count)
        .map(|index| {
            let mut record = observation(
                &format!("{prefix}-obs-{index:05}"),
                index as i64,
                &format!("{prefix}-secret-{index:05}"),
            );
            record.searchable_text = Some(format!("scale-needle {prefix} {index:05}"));
            record.payload = json!({"index": index, "kind": "synthetic-scale"});
            record
        })
        .collect();
    let visuals = (0..count)
        .map(|index| {
            visual(
                &format!("{prefix}-shot-{index:05}"),
                index as i64,
                &format!("{prefix}-blob-{index:05}"),
                Some(&format!("scale-ocr {prefix} {index:05}")),
            )
        })
        .collect();
    SyntheticScene {
        schema_version: 1,
        observations,
        snapshots: Vec::new(),
        visual_evidence: visuals,
        gaps: Vec::new(),
    }
}

fn run_scale_case(count: usize, prefix: &str) {
    let directory = tempdir().unwrap();
    let path = directory.path().join(format!("{prefix}.sqlite3"));
    let provider = FixedKeyProvider::new(23);
    let store = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
    let scene = large_scene(count, prefix);
    let report = store.import_scene(&scene).unwrap();
    assert_eq!(report.observations_inserted, count);
    assert_eq!(report.visual_evidence_inserted, count);
    assert_eq!(report.duplicates_skipped, 0);
    assert_eq!(
        store.stats().unwrap(),
        StoreStats {
            observations: count,
            snapshots: 0,
            visual_evidence: count,
            gaps: 0,
        }
    );
    let last_id = format!("{prefix}-obs-{:05}", count - 1);
    let needle = format!("scale-needle {prefix} {:05}", count - 1);
    assert_eq!(
        store.get_observation(&last_id).unwrap().unwrap().id,
        last_id
    );
    let search = store
        .search(&SearchQuery {
            text: Some(needle),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(search.observations.len(), 1);
    assert_eq!(search.observations[0].observation.id, last_id);
    let context = store
        .query_context(&ContextQuery::at(ts(count as i64 + 10)))
        .unwrap();
    assert_eq!(context.observations.len(), 1);
    assert_eq!(context.observations[0].observation.id, last_id);
    assert_eq!(context.visual_evidence.len(), 1);

    let before = read_envelopes(&path);
    let mut updated = scene.visual_evidence[0].clone();
    updated.ocr_text = Some("updated scale row".into());
    store.upsert_visual_evidence(&updated).unwrap();
    let after = read_envelopes(&path);
    assert_eq!(after.len(), before.len());
    let changed = after
        .iter()
        .filter(|(key, envelope)| before.get(*key) != Some(*envelope))
        .count();
    assert_eq!(changed, 1);
    drop(scene);
    drop(store);

    let reopened = EncryptedSqliteContextStore::open(&path, provider, None).unwrap();
    assert_eq!(reopened.stats().unwrap().observations, count);
    assert_eq!(
        reopened.get_observation(&last_id).unwrap().unwrap().id,
        last_id
    );
}

#[test]
fn thousand_and_ten_thousand_record_stores_remain_consistent() {
    run_scale_case(1_000, "scale1k");
    run_scale_case(10_000, "scale10k");
}

#[test]
fn invalid_scene_and_delete_range_roll_back_without_writing_rows() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("rollback.sqlite3");
    let provider = FixedKeyProvider::new(29);
    let store = EncryptedSqliteContextStore::open(&path, provider, None).unwrap();
    let mut scene = SyntheticScene {
        schema_version: 1,
        observations: vec![
            observation("obs-valid", 0, "VALID"),
            observation("obs-invalid", 60, "INVALID"),
        ],
        ..SyntheticScene::default()
    };
    scene.observations[1].object_id.clear();
    let error = store.import_scene(&scene).unwrap_err();
    assert!(matches!(error, CoreError::InvalidInput(_)));
    assert_eq!(store.stats().unwrap(), StoreStats::default());
    assert!(read_envelopes(&path).is_empty());

    let valid = observation("obs-valid", 0, "VALID");
    assert!(store.insert_observation(&valid).unwrap());
    let error = store
        .delete(&DeleteFilter {
            from: Some(ts(60)),
            to: Some(ts(0)),
            ..DeleteFilter::default()
        })
        .unwrap_err();
    assert!(matches!(error, CoreError::InvalidInput(_)));
    assert_eq!(store.stats().unwrap().observations, 1);
    assert_eq!(store.get_observation("obs-valid").unwrap(), Some(valid));
}

#[derive(Default)]
struct TrackingBlobs {
    deleted: Mutex<Vec<String>>,
}

impl BlobStore for TrackingBlobs {
    fn put(&self, _id: &str, _plaintext: &[u8]) -> CoreResult<()> {
        Ok(())
    }

    fn get(&self, _id: &str) -> CoreResult<Vec<u8>> {
        Ok(Vec::new())
    }

    fn delete(&self, id: &str) -> CoreResult<()> {
        self.deleted.lock().unwrap().push(id.to_owned());
        Ok(())
    }

    fn exists(&self, _id: &str) -> CoreResult<bool> {
        Ok(true)
    }
}

#[test]
fn incremental_mutations_only_rewrite_affected_rows_and_hide_plaintext() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("incremental.sqlite3");
    let provider = FixedKeyProvider::new(7);
    let store = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();

    let obs_one = observation("obs-1", 0, "SECRET_ALPHA");
    let obs_two = observation("obs-2", 60, "SECRET_BETA");
    let snap_one = snapshot("snap-1", 30);
    let shot_one = visual("shot-1", 30, "blob-1", Some("OCR_SECRET_GAMMA"));
    let gap_one = gap("gap-1", 10, 20);
    assert!(store.insert_observation(&obs_one).unwrap());
    assert!(store.insert_observation(&obs_two).unwrap());
    assert!(store.insert_workspace_snapshot(&snap_one).unwrap());
    assert!(store.insert_visual_evidence(&shot_one).unwrap());
    assert!(store.insert_gap(&gap_one).unwrap());

    let initial = read_envelopes(&path);
    assert_eq!(initial.len(), 5);
    assert!(initial.keys().all(|(_, key)| key.len() == 32));
    assert!(initial
        .keys()
        .all(|(_, key)| { key.as_slice() != b"obs-1" && key.as_slice() != b"shot-1" }));
    assert_eq!(
        store.schema_version(),
        SCHEMA_VERSION,
        "encrypted store must use the incremental schema"
    );
    assert_bytes_absent(
        &path,
        &[
            "obs-1",
            "object-obs-1",
            "SECRET_ALPHA",
            "OCR_SECRET_GAMMA",
            "Title SECRET_BETA",
        ],
    );

    let before_insert = read_envelopes(&path);
    let obs_three = observation("obs-3", 120, "SECRET_DELTA");
    assert!(store.insert_observation(&obs_three).unwrap());
    let after_insert = read_envelopes(&path);
    assert_eq!(after_insert.len(), before_insert.len() + 1);
    for (key, envelope) in &before_insert {
        assert_eq!(after_insert.get(key), Some(envelope));
    }
    let added = after_insert
        .keys()
        .filter(|key| !before_insert.contains_key(*key))
        .collect::<Vec<_>>();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].0, "observation");

    let mut duplicate = obs_three.clone();
    duplicate.searchable_text = Some("duplicate must not rewrite".into());
    assert!(!store.insert_observation(&duplicate).unwrap());
    assert_eq!(read_envelopes(&path), after_insert);

    let before_upsert = after_insert;
    let mut updated_shot = shot_one.clone();
    updated_shot.ocr_text = Some("updated OCR secret".into());
    store.upsert_visual_evidence(&updated_shot).unwrap();
    let after_upsert = read_envelopes(&path);
    assert_eq!(after_upsert.len(), before_upsert.len());
    let changed = after_upsert
        .iter()
        .filter(|(key, envelope)| before_upsert.get(*key) != Some(*envelope))
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, "visual_evidence");

    let before_gap_upsert = after_upsert;
    let mut updated_gap = gap_one.clone();
    updated_gap.detail = Some("updated gap".into());
    store.upsert_gap(&updated_gap).unwrap();
    let after_gap_upsert = read_envelopes(&path);
    let changed = after_gap_upsert
        .iter()
        .filter(|(key, envelope)| before_gap_upsert.get(*key) != Some(*envelope))
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, "gap");

    let before_delete = after_gap_upsert;
    assert!(store.delete_visual_evidence_by_id("shot-1").unwrap());
    let after_delete = read_envelopes(&path);
    assert_eq!(after_delete.len(), before_delete.len() - 1);
    for (key, envelope) in &after_delete {
        assert_eq!(before_delete.get(key), Some(envelope));
    }
    let removed = before_delete
        .keys()
        .filter(|key| !after_delete.contains_key(*key))
        .collect::<Vec<_>>();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].0, "visual_evidence");
    assert!(!store.delete_visual_evidence_by_id("shot-1").unwrap());
    assert_eq!(read_envelopes(&path), after_delete);
}

#[test]
fn v1_schema_migrates_transactionally_and_duplicate_or_corrupt_v1_rolls_back() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("legacy.sqlite3");
    let key = MasterKey::from_bytes([9; 32]);
    let cipher = FieldCipher::new(&key);
    let legacy_obs = observation("obs-legacy", 0, "LEGACY_SECRET");
    let legacy_snapshot = snapshot("snap-legacy", 30);
    let mut legacy_visual = visual("shot-legacy", 30, "blob-legacy", Some("LEGACY_OCR"));
    legacy_visual.related_observation_ids = vec!["obs-legacy".into()];
    let legacy_gap = gap("gap-legacy", 10, 20);
    let connection = init_v1(&path);
    insert_v1(&connection, &cipher, "observation", &legacy_obs);
    insert_v1(&connection, &cipher, "snapshot", &legacy_snapshot);
    insert_v1(&connection, &cipher, "visual_evidence", &legacy_visual);
    insert_v1(&connection, &cipher, "gap", &legacy_gap);
    drop(connection);

    let provider = FixedKeyProvider::with_key(key.clone(), true);
    let legacy_before_failure = legacy_rows(&path);
    let wrong = FixedKeyProvider::with_key(MasterKey::from_bytes([10; 32]), true);
    let error = open_error(EncryptedSqliteContextStore::open(&path, wrong, None));
    assert!(matches!(error, CoreError::Storage(_)), "{error}");
    assert!(error.to_string().contains("cannot decrypt observation"));
    assert_eq!(legacy_rows(&path), legacy_before_failure);
    let wrong_key_version: i64 = Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(wrong_key_version, LEGACY_SCHEMA_VERSION);
    assert!(!table_exists(&path, "encrypted_context_meta"));

    {
        let store = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
        assert_eq!(store.schema_version(), SCHEMA_VERSION);
        assert_eq!(
            store.stats().unwrap(),
            StoreStats {
                observations: 1,
                snapshots: 1,
                visual_evidence: 1,
                gaps: 1,
            }
        );
        assert_eq!(
            store.get_observation("obs-legacy").unwrap(),
            Some(legacy_obs)
        );
        assert_eq!(
            store.get_visual_evidence("shot-legacy").unwrap(),
            Some(legacy_visual.clone())
        );
        assert_eq!(store.all_visual_evidence().unwrap(), vec![legacy_visual]);
        let search = store
            .search(&SearchQuery {
                text: Some("LEGACY_SECRET".into()),
                ..SearchQuery::default()
            })
            .unwrap();
        assert_eq!(search.observations.len(), 1);
        assert_eq!(search.observations[0].observation.id, "obs-legacy");
        assert_eq!(
            store
                .query_context(&ContextQuery::at(ts(45)))
                .unwrap()
                .observations
                .len(),
            1
        );
        assert_eq!(
            store
                .list_gaps(&TimeRange {
                    from: ts(0),
                    to: ts(60),
                })
                .unwrap()
                .len(),
            1
        );
    }

    let connection = Connection::open(&path).unwrap();
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let mut statement = connection
        .prepare("PRAGMA table_info(encrypted_context_records)")
        .unwrap();
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(columns, vec!["kind", "object_key", "envelope"]);
    drop(statement);
    drop(connection);
    assert_eq!(read_envelopes(&path).len(), 4);
    assert_bytes_absent(&path, &["obs-legacy", "LEGACY_SECRET", "LEGACY_OCR"]);

    let migrated_envelopes = read_envelopes(&path);
    let reopened = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
    assert_eq!(
        reopened.stats().unwrap(),
        StoreStats {
            observations: 1,
            snapshots: 1,
            visual_evidence: 1,
            gaps: 1,
        }
    );
    assert_eq!(read_envelopes(&path), migrated_envelopes);
    let search = reopened
        .search(&SearchQuery {
            text: Some("LEGACY_SECRET".into()),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(search.observations.len(), 1);
    assert_eq!(search.observations[0].observation.id, "obs-legacy");
    drop(reopened);

    let duplicate_path = directory.path().join("legacy-duplicate.sqlite3");
    let duplicate_connection = init_v1(&duplicate_path);
    insert_v1(
        &duplicate_connection,
        &cipher,
        "observation",
        &observation("obs-duplicate", 0, "FIRST"),
    );
    insert_v1(
        &duplicate_connection,
        &cipher,
        "observation",
        &observation("obs-duplicate", 60, "SECOND"),
    );
    drop(duplicate_connection);
    let before = legacy_rows(&duplicate_path);
    let error = open_error(EncryptedSqliteContextStore::open(
        &duplicate_path,
        provider.clone(),
        None,
    ));
    assert!(
        error
            .to_string()
            .contains("duplicate encrypted observation record id"),
        "{error}"
    );
    assert_eq!(legacy_rows(&duplicate_path), before);
    let duplicate_version: i64 = Connection::open(&duplicate_path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(duplicate_version, LEGACY_SCHEMA_VERSION);
    assert!(!table_exists(&duplicate_path, "encrypted_context_meta"));
    let duplicate_connection = Connection::open(&duplicate_path).unwrap();
    duplicate_connection
        .execute(
            "DELETE FROM encrypted_context_records WHERE row_id = (
                 SELECT MAX(row_id) FROM encrypted_context_records
             )",
            [],
        )
        .unwrap();
    drop(duplicate_connection);
    let recovered =
        EncryptedSqliteContextStore::open(&duplicate_path, provider.clone(), None).unwrap();
    assert_eq!(recovered.stats().unwrap().observations, 1);
    assert_eq!(
        recovered.get_observation("obs-duplicate").unwrap(),
        Some(observation("obs-duplicate", 0, "FIRST"))
    );
    drop(recovered);

    let corrupt_path = directory.path().join("legacy-corrupt.sqlite3");
    let corrupt_connection = init_v1(&corrupt_path);
    insert_v1(
        &corrupt_connection,
        &cipher,
        "observation",
        &observation("obs-corrupt", 0, "CORRUPT_SECRET"),
    );
    drop(corrupt_connection);
    let connection = Connection::open(&corrupt_path).unwrap();
    let original_envelope: Vec<u8> = connection
        .query_row(
            "SELECT envelope FROM encrypted_context_records LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut envelope = original_envelope.clone();
    let last = envelope.len() - 1;
    envelope[last] ^= 0x01;
    connection
        .execute(
            "UPDATE encrypted_context_records SET envelope = ?1 WHERE row_id = 1",
            [envelope],
        )
        .unwrap();
    drop(connection);
    let before = legacy_rows(&corrupt_path);
    let error = open_error(EncryptedSqliteContextStore::open(
        &corrupt_path,
        provider.clone(),
        None,
    ));
    let message = error.to_string();
    assert!(
        message.contains("cannot decrypt observation legacy row"),
        "{message}"
    );
    assert!(!message.contains("CORRUPT_SECRET"), "{message}");
    assert_eq!(legacy_rows(&corrupt_path), before);
    let corrupt_version: i64 = Connection::open(&corrupt_path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(corrupt_version, LEGACY_SCHEMA_VERSION);
    assert!(!table_exists(&corrupt_path, "encrypted_context_meta"));
    let error = open_error(EncryptedSqliteContextStore::open(
        &corrupt_path,
        provider.clone(),
        None,
    ));
    assert!(error
        .to_string()
        .contains("cannot decrypt observation legacy row"));
    assert_eq!(legacy_rows(&corrupt_path), before);

    let connection = Connection::open(&corrupt_path).unwrap();
    connection
        .execute(
            "UPDATE encrypted_context_records SET envelope = ?1 WHERE row_id = 1",
            [original_envelope],
        )
        .unwrap();
    drop(connection);
    let recovered = EncryptedSqliteContextStore::open(&corrupt_path, provider, None).unwrap();
    assert_eq!(recovered.stats().unwrap().observations, 1);
    let search = recovered
        .search(&SearchQuery {
            text: Some("CORRUPT_SECRET".into()),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(search.observations.len(), 1);
}

#[test]
fn reopen_stats_and_targeted_reads_do_not_decrypt_unrelated_history() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("streaming.sqlite3");
    let provider = FixedKeyProvider::new(11);
    let store = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
    let good = observation("obs-good", 0, "GOOD_SECRET");
    let bad = observation("obs-bad", 60, "BAD_SECRET_SHOULD_NOT_LEAK");
    let shot = visual("shot-good", 30, "blob-good", Some("OCR_GOOD"));
    let gap_good = gap("gap-good", 10, 20);
    assert!(store.insert_observation(&good).unwrap());
    let first = read_envelopes(&path);
    assert!(store.insert_observation(&bad).unwrap());
    let second = read_envelopes(&path);
    let bad_key = second
        .keys()
        .find(|key| !first.contains_key(*key))
        .unwrap()
        .1
        .clone();
    assert!(store.insert_visual_evidence(&shot).unwrap());
    assert!(store.insert_gap(&gap_good).unwrap());
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let mut envelope: Vec<u8> = connection
        .query_row(
            "SELECT envelope FROM encrypted_context_records
             WHERE kind = 'observation' AND object_key = ?1",
            [bad_key.as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    let last = envelope.len() - 1;
    envelope[last] ^= 0x01;
    connection
        .execute(
            "UPDATE encrypted_context_records SET envelope = ?1
             WHERE kind = 'observation' AND object_key = ?2",
            params![envelope, bad_key.as_slice()],
        )
        .unwrap();
    drop(connection);

    let reopened = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
    assert_eq!(
        reopened.stats().unwrap(),
        StoreStats {
            observations: 2,
            snapshots: 0,
            visual_evidence: 1,
            gaps: 1,
        },
        "stats must use SQL counts without decrypting record envelopes"
    );
    assert_eq!(reopened.get_observation("obs-good").unwrap(), Some(good));
    assert_eq!(reopened.get_observation("obs-missing").unwrap(), None);
    assert_eq!(
        reopened.get_visual_evidence("shot-good").unwrap(),
        Some(shot.clone())
    );
    assert_eq!(reopened.all_visual_evidence().unwrap(), vec![shot]);
    assert_eq!(
        reopened
            .list_gaps(&TimeRange {
                from: ts(0),
                to: ts(60),
            })
            .unwrap(),
        vec![gap_good]
    );
    let error = reopened.get_observation("obs-bad").unwrap_err();
    assert!(error
        .to_string()
        .contains("cannot decrypt observation record"));
    let error = reopened
        .search(&SearchQuery {
            text: Some("BAD_SECRET_SHOULD_NOT_LEAK".into()),
            ..SearchQuery::default()
        })
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("cannot decrypt observation record"),
        "{message}"
    );
    assert!(!message.contains("BAD_SECRET_SHOULD_NOT_LEAK"), "{message}");
    assert!(reopened.query_context(&ContextQuery::at(ts(120))).is_err());
    drop(reopened);

    let wrong = FixedKeyProvider::new(99);
    let error = open_error(EncryptedSqliteContextStore::open(&path, wrong, None));
    assert!(matches!(error, CoreError::PermissionDenied(_)), "{error}");
    assert!(error
        .to_string()
        .contains("invalid_key_for_encrypted_store"));
}

#[test]
fn ciphertext_is_bound_to_row_context_and_lock_state_fails_closed() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("bound.sqlite3");
    let provider = FixedKeyProvider::new(13);
    let store = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
    let obs_a = observation("obs-a", 0, "SECRET_A");
    let obs_b = observation("obs-b", 60, "SECRET_B");
    assert!(store.insert_observation(&obs_a).unwrap());
    let first = read_envelopes(&path);
    assert!(store.insert_observation(&obs_b).unwrap());
    let second = read_envelopes(&path);
    let key_b = second
        .keys()
        .find(|key| !first.contains_key(*key))
        .unwrap()
        .1
        .clone();
    let envelope_a = first.values().next().unwrap().clone();
    drop(store);

    let connection = Connection::open(&path).unwrap();
    connection
        .execute(
            "UPDATE encrypted_context_records SET envelope = ?1
             WHERE kind = 'observation' AND object_key = ?2",
            params![envelope_a, key_b.as_slice()],
        )
        .unwrap();
    drop(connection);

    let store = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
    let error = store.get_observation("obs-b").unwrap_err();
    assert!(error
        .to_string()
        .contains("cannot decrypt observation record"));
    assert_eq!(store.get_observation("obs-a").unwrap(), Some(obs_a));

    let gap_record = gap("gap-lock", 0, 10);
    let visual_record = visual("shot-lock", 0, "blob-lock", None);
    assert!(store.insert_gap(&gap_record).unwrap());
    assert!(store.insert_visual_evidence(&visual_record).unwrap());
    provider.lock();
    assert!(matches!(store.stats(), Err(CoreError::PermissionDenied(_))));
    assert!(matches!(
        store.search(&SearchQuery::default()),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.query_context(&ContextQuery::at(ts(0))),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.list_gaps(&TimeRange {
            from: ts(0),
            to: ts(10),
        }),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.insert_observation(&observation("obs-locked", 90, "LOCKED")),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.upsert_gap(&gap_record),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.delete_visual_evidence_by_id("shot-lock"),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.delete(&DeleteFilter::default()),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(store.get_observation("obs-a").is_err());
    assert!(store.all_visual_evidence().is_err());
    assert!(EncryptedSqliteContextStore::open(&path, provider.clone(), None).is_err());
    drop(store);
    provider.unlock();
    let reopened = EncryptedSqliteContextStore::open(&path, provider, None).unwrap();
    assert_eq!(reopened.stats().unwrap().gaps, 1);

    let legacy_path = directory.path().join("locked-legacy.sqlite3");
    let key = MasterKey::from_bytes([77; 32]);
    let connection = init_v1(&legacy_path);
    insert_v1(
        &connection,
        &FieldCipher::new(&key),
        "observation",
        &observation("obs-legacy-locked", 0, "LOCKED_V1"),
    );
    drop(connection);
    let locked = FixedKeyProvider::with_key(key, false);
    assert!(EncryptedSqliteContextStore::open(&legacy_path, locked, None).is_err());
    let version: i64 = Connection::open(&legacy_path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, LEGACY_SCHEMA_VERSION);
    assert!(!table_exists(&legacy_path, "encrypted_context_meta"));
}
