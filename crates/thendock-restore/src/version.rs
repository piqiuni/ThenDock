use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thendock_core::{CoreError, CoreResult, GitEvidence, Timestamp, VersionDiff, VersionEvidence};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMetadata {
    pub kind: FileKind,
    pub size: u64,
    pub modified_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileProbeResult {
    Missing,
    Present(FileMetadata),
}

/// Filesystem facts needed to revalidate a file or workspace target.
pub trait FileProbe: Send + Sync {
    fn probe(&self, path: &Path) -> CoreResult<FileProbeResult>;
}

/// Current version facts expressed in the shared `VersionEvidence` model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbedVersion {
    pub metadata: Option<VersionEvidence>,
    pub content_hash: Option<VersionEvidence>,
    pub git_head: Option<VersionEvidence>,
}

pub trait VersionProbe: Send + Sync {
    fn probe(&self, path: &Path) -> CoreResult<ProbedVersion>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemFileProbe;

impl FileProbe for SystemFileProbe {
    fn probe(&self, path: &Path) -> CoreResult<FileProbeResult> {
        match fs::metadata(path) {
            Ok(metadata) => Ok(FileProbeResult::Present(FileMetadata {
                kind: if metadata.is_dir() {
                    FileKind::Directory
                } else {
                    FileKind::File
                },
                size: metadata.len(),
                modified_at: metadata.modified().ok().and_then(system_time_to_timestamp),
            })),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(FileProbeResult::Missing)
            }
            Err(error) => Err(CoreError::Io(error)),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SystemVersionProbe {
    include_content_hash: bool,
    include_git: bool,
}

impl Default for SystemVersionProbe {
    fn default() -> Self {
        Self {
            include_content_hash: false,
            include_git: true,
        }
    }
}

impl SystemVersionProbe {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_content_hash(mut self, enabled: bool) -> Self {
        self.include_content_hash = enabled;
        self
    }

    pub fn with_git(mut self, enabled: bool) -> Self {
        self.include_git = enabled;
        self
    }
}

impl VersionProbe for SystemVersionProbe {
    fn probe(&self, path: &Path) -> CoreResult<ProbedVersion> {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProbedVersion::default())
            }
            Err(error) => return Err(CoreError::Io(error)),
        };
        let file_meta = FileMetadata {
            kind: if metadata.is_dir() {
                FileKind::Directory
            } else {
                FileKind::File
            },
            size: metadata.len(),
            modified_at: metadata.modified().ok().and_then(system_time_to_timestamp),
        };
        let mut probed = ProbedVersion {
            metadata: Some(file_metadata_evidence(&file_meta)),
            content_hash: None,
            git_head: None,
        };
        if self.include_content_hash && file_meta.kind == FileKind::File {
            probed.content_hash = Some(evidence_content_hash(&sha256_file(path)?));
        }
        if self.include_git {
            probed.git_head = discover_git_head(path);
        }
        Ok(probed)
    }
}

pub fn file_metadata_evidence(metadata: &FileMetadata) -> VersionEvidence {
    let mtime_ms = metadata.modified_at.map(|time| time.timestamp_millis());
    let value = match mtime_ms {
        Some(value) => format!("size={};mtime_ms={value}", metadata.size),
        None => format!("size={};mtime_ms=unknown", metadata.size),
    };
    let detail = serde_json::json!({
        "size": metadata.size,
        "mtime_ms": mtime_ms,
    });
    VersionEvidence {
        kind: "file_metadata".into(),
        value,
        detail: Some(detail.to_string()),
        observed_at: None,
    }
}

pub fn evidence_content_hash(hash: &str) -> VersionEvidence {
    let normalized = normalize_hash(hash);
    VersionEvidence {
        kind: "content_hash".into(),
        value: format!("sha256:{normalized}"),
        detail: None,
        observed_at: None,
    }
}

pub fn evidence_git_head(commit: &str, branch: Option<&str>) -> VersionEvidence {
    VersionEvidence {
        kind: "git_head".into(),
        value: commit.trim().to_owned(),
        detail: branch.map(|branch| format!("ref={branch}")),
        observed_at: None,
    }
}

fn system_time_to_timestamp(time: SystemTime) -> Option<Timestamp> {
    let duration = time.duration_since(UNIX_EPOCH).ok()?;
    let millis = i64::try_from(duration.as_millis()).ok()?;
    Utc.timestamp_millis_opt(millis).single()
}

fn sha256_file(path: &Path) -> CoreResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn normalize_hash(hash: &str) -> String {
    hash.trim()
        .strip_prefix("sha256:")
        .unwrap_or(hash.trim())
        .to_ascii_lowercase()
}

fn discover_git_head(path: &Path) -> Option<VersionEvidence> {
    let start = if path.is_dir() { path } else { path.parent()? };
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_dir() {
            return read_git_dir(&dot_git);
        }
        if dot_git.is_file() {
            let text = fs::read_to_string(&dot_git).ok()?;
            let relative = text.trim().strip_prefix("gitdir:")?.trim();
            let git_dir = if Path::new(relative).is_absolute() {
                PathBuf::from(relative)
            } else {
                ancestor.join(relative)
            };
            return read_git_dir(&git_dir);
        }
    }
    None
}

fn read_git_dir(git_dir: &Path) -> Option<VersionEvidence> {
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref:").map(str::trim) {
        if let Ok(hash) = fs::read_to_string(git_dir.join(reference)) {
            return nonempty_hash(hash.trim()).map(|hash| evidence_git_head(hash, Some(reference)));
        }
        if let Ok(packed) = fs::read_to_string(git_dir.join("packed-refs")) {
            for line in packed.lines() {
                let mut fields = line.split_whitespace();
                let hash = fields.next().unwrap_or_default();
                let name = fields.next().unwrap_or_default();
                if name == reference && !hash.starts_with('#') {
                    return nonempty_hash(hash)
                        .map(|hash| evidence_git_head(hash, Some(reference)));
                }
            }
        }
        None
    } else {
        nonempty_hash(head).map(|hash| evidence_git_head(hash, None))
    }
}

fn nonempty_hash(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() >= 7
        && value.len() <= 64
        && value.chars().all(|ch| ch.is_ascii_hexdigit()))
    .then_some(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionAssessment {
    Unchanged {
        current: Option<VersionEvidence>,
        checked: Vec<String>,
    },
    Changed {
        diff: VersionDiff,
    },
    Unknown {
        reason: String,
        previous: Option<VersionEvidence>,
        current: Option<VersionEvidence>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileTargetCheck {
    Missing,
    WrongKind {
        expected: FileKind,
        actual: FileKind,
    },
    Unchanged {
        current_state: String,
        current: Option<VersionEvidence>,
    },
    Changed {
        current_state: String,
        diff: VersionDiff,
    },
    Unknown {
        current_state: String,
        reason: String,
    },
    ProbeError {
        reason: String,
    },
}

enum EvidenceFamily {
    Metadata,
    Size,
    ModifiedTime,
    ContentHash,
    GitHead,
    Other,
}

fn evidence_family(kind: &str) -> EvidenceFamily {
    match kind.trim().to_ascii_lowercase().as_str() {
        "file_metadata" | "metadata" => EvidenceFamily::Metadata,
        "size" | "file_size" => EvidenceFamily::Size,
        "mtime" | "modified_at" | "modified_time" | "file_mtime" => EvidenceFamily::ModifiedTime,
        "content_hash" | "sha256" | "file_hash" => EvidenceFamily::ContentHash,
        "git_head" | "git_commit" => EvidenceFamily::GitHead,
        _ => EvidenceFamily::Other,
    }
}

pub fn compare_version_evidence(
    historical: Option<&VersionEvidence>,
    historical_git: Option<&GitEvidence>,
    current: &ProbedVersion,
) -> VersionAssessment {
    let mut history = Vec::new();
    if let Some(evidence) = historical {
        history.push(evidence.clone());
    }
    if let Some(commit) = historical_git.and_then(|git| git.commit.as_deref()) {
        if !history
            .iter()
            .any(|evidence| matches!(evidence_family(&evidence.kind), EvidenceFamily::GitHead))
        {
            history.push(evidence_git_head(commit, None));
        }
    }
    if history.is_empty() {
        return VersionAssessment::Unknown {
            reason: "No historical version metadata was available to compare; the current version cannot be verified.".into(),
            previous: None,
            current: current.metadata.clone(),
        };
    }

    let mut changes = Vec::new();
    let mut unknown = Vec::new();
    let mut checked = Vec::new();
    let first_current = current_for(&history[0], current).cloned();

    for evidence in &history {
        let Some(current_evidence) = current_for(evidence, current) else {
            unknown.push(format!(
                "current `{}` evidence is unavailable",
                evidence.kind
            ));
            continue;
        };
        match compare_evidence(evidence, current_evidence) {
            Ok(mut differences) => {
                checked.push(evidence.kind.clone());
                changes.append(&mut differences);
            }
            Err(reason) => unknown.push(reason),
        }
    }

    if !changes.is_empty() {
        let summary = format!(
            "Version changed since capture ({}). The current on-disk version will be opened; nothing is overwritten or rolled back.",
            changes.join("; ")
        );
        return VersionAssessment::Changed {
            diff: VersionDiff {
                changed: true,
                previous: history.first().cloned(),
                current: first_current.or_else(|| current.metadata.clone()),
                summary,
            },
        };
    }
    if !unknown.is_empty() {
        return VersionAssessment::Unknown {
            reason: format!(
                "Version status is unknown: {}. The current target can be opened without overwriting or rolling back.",
                unknown.join("; ")
            ),
            previous: history.first().cloned(),
            current: first_current.or_else(|| current.metadata.clone()),
        };
    }
    VersionAssessment::Unchanged {
        current: first_current,
        checked,
    }
}

fn current_for<'a>(
    historical: &VersionEvidence,
    current: &'a ProbedVersion,
) -> Option<&'a VersionEvidence> {
    match evidence_family(&historical.kind) {
        EvidenceFamily::Metadata | EvidenceFamily::Size | EvidenceFamily::ModifiedTime => {
            current.metadata.as_ref()
        }
        EvidenceFamily::ContentHash => current.content_hash.as_ref(),
        EvidenceFamily::GitHead => current.git_head.as_ref(),
        EvidenceFamily::Other => current
            .metadata
            .iter()
            .chain(current.content_hash.iter())
            .chain(current.git_head.iter())
            .find(|evidence| evidence.kind.eq_ignore_ascii_case(&historical.kind)),
    }
}

#[derive(Debug, Default)]
struct ParsedFileMetadata {
    size: Option<u64>,
    mtime_ms: Option<i64>,
}

fn compare_evidence(
    historical: &VersionEvidence,
    current: &VersionEvidence,
) -> Result<Vec<String>, String> {
    match evidence_family(&historical.kind) {
        EvidenceFamily::Metadata => compare_metadata(historical, current),
        EvidenceFamily::Size => compare_single_field(historical, current, "size", |parsed| {
            parsed.size.map(i128::from)
        }),
        EvidenceFamily::ModifiedTime => {
            compare_single_field(historical, current, "modified time", |parsed| {
                parsed.mtime_ms.map(|value| value as i128)
            })
        }
        EvidenceFamily::ContentHash => {
            if normalize_hash(&historical.value) == normalize_hash(&current.value) {
                Ok(Vec::new())
            } else {
                Ok(vec!["content hash changed".into()])
            }
        }
        EvidenceFamily::GitHead => {
            let old = normalize_commit(&historical.value);
            let new = normalize_commit(&current.value);
            let same = old == new
                || (old.len().min(new.len()) >= 7
                    && (old.starts_with(&new) || new.starts_with(&old)));
            if same {
                Ok(Vec::new())
            } else {
                Ok(vec!["Git HEAD changed".into()])
            }
        }
        EvidenceFamily::Other => {
            if historical.value.trim() == current.value.trim() {
                Ok(Vec::new())
            } else {
                Ok(vec![format!("`{}` changed", historical.kind)])
            }
        }
    }
}

fn compare_single_field(
    historical: &VersionEvidence,
    current: &VersionEvidence,
    label: &str,
    getter: impl Fn(&ParsedFileMetadata) -> Option<i128>,
) -> Result<Vec<String>, String> {
    let old = parse_metadata(historical);
    let new = parse_metadata(current);
    let old_value = getter(&old);
    let new_value = getter(&new);
    match (old_value, new_value) {
        (Some(old_value), Some(new_value)) if old_value != new_value => {
            Ok(vec![format!("{label} changed")])
        }
        (Some(_), Some(_)) => Ok(Vec::new()),
        (Some(_), None) => Err(format!("current {label} metadata is unavailable")),
        (None, _) => Err(format!("historical {label} metadata could not be parsed")),
    }
}

fn compare_metadata(
    historical: &VersionEvidence,
    current: &VersionEvidence,
) -> Result<Vec<String>, String> {
    let old = parse_metadata(historical);
    let new = parse_metadata(current);
    if old.size.is_none() && old.mtime_ms.is_none() {
        return if historical.value.trim() == current.value.trim() {
            Ok(Vec::new())
        } else {
            Ok(vec!["file metadata changed".into()])
        };
    }
    let mut differences = Vec::new();
    if let Some(old_size) = old.size {
        let Some(new_size) = new.size else {
            return Err("current file size metadata is unavailable".into());
        };
        if old_size != new_size {
            differences.push("file size changed".into());
        }
    }
    if let Some(old_mtime) = old.mtime_ms {
        let Some(new_mtime) = new.mtime_ms else {
            return Err("current modified-time metadata is unavailable".into());
        };
        if old_mtime != new_mtime {
            differences.push("modified time changed".into());
        }
    }
    Ok(differences)
}

fn parse_metadata(evidence: &VersionEvidence) -> ParsedFileMetadata {
    let mut parsed = ParsedFileMetadata::default();
    if let Some(detail) = evidence.detail.as_deref() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(detail) {
            parsed.size = value.get("size").and_then(json_u64);
            parsed.mtime_ms = value
                .get("mtime_ms")
                .or_else(|| value.get("modified_ms"))
                .and_then(json_i64);
        }
    }
    for token in evidence.value.split([';', ',', ' ']) {
        let Some((key, raw)) = token.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "size" | "file_size" => {
                parsed.size = parsed.size.or_else(|| raw.trim().parse().ok());
            }
            "mtime_ms" | "modified_ms" | "mtime" => {
                parsed.mtime_ms = parsed.mtime_ms.or_else(|| parse_timestamp_ms(raw));
            }
            _ => {}
        }
    }
    if parsed.size.is_none() {
        parsed.size = evidence.value.trim().parse().ok();
    }
    if parsed.mtime_ms.is_none() {
        parsed.mtime_ms = parse_timestamp_ms(&evidence.value);
    }
    parsed
}

fn json_u64(value: &serde_json::Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn json_i64(value: &serde_json::Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn parse_timestamp_ms(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if let Ok(value) = raw.parse::<i64>() {
        return Some(if value.abs() >= 100_000_000_000 {
            value
        } else {
            value.saturating_mul(1000)
        });
    }
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|value| value.timestamp_millis())
}

fn normalize_commit(commit: &str) -> String {
    commit
        .trim()
        .strip_prefix("commit:")
        .unwrap_or(commit.trim())
        .to_ascii_lowercase()
}

/// Revalidate one recorded file and compare its historical evidence with the
/// current on-disk version. This never modifies, overwrites or rolls back a
/// file. Missing comparison metadata is reported explicitly as unknown.
pub fn assess_versioned_file(
    path: &Path,
    historical: Option<&VersionEvidence>,
    historical_git: Option<&GitEvidence>,
    file_probe: &dyn FileProbe,
    version_probe: &dyn VersionProbe,
) -> FileTargetCheck {
    let metadata = match file_probe.probe(path) {
        Ok(FileProbeResult::Missing) => return FileTargetCheck::Missing,
        Ok(FileProbeResult::Present(metadata)) => metadata,
        Err(_) => {
            return FileTargetCheck::ProbeError {
                reason: "File metadata probe failed; current file state is unknown.".into(),
            }
        }
    };
    if metadata.kind != FileKind::File {
        return FileTargetCheck::WrongKind {
            expected: FileKind::File,
            actual: metadata.kind,
        };
    }

    let has_historical_git = historical_git
        .and_then(|git| git.commit.as_deref())
        .is_some();
    if historical.is_none() && !has_historical_git {
        return FileTargetCheck::Unknown {
            current_state: "version=unknown; opens_current=true".into(),
            reason: "No version metadata was recorded, so the current file cannot be verified. Opening it will use the current on-disk version and never overwrite or roll back content.".into(),
        };
    }

    let current = match version_probe.probe(path) {
        Ok(current) => current,
        Err(_) => {
            return FileTargetCheck::Unknown {
                current_state: "version=unknown; opens_current=true".into(),
                reason: "The current version could not be probed, so its change status is unknown. Opening it will use the current on-disk version and never overwrite or roll back content.".into(),
            }
        }
    };

    match compare_version_evidence(historical, historical_git, &current) {
        VersionAssessment::Unchanged { current, .. } => FileTargetCheck::Unchanged {
            current_state: "version=unchanged; opens_current=true".into(),
            current,
        },
        VersionAssessment::Changed { diff } => FileTargetCheck::Changed {
            current_state: "version=changed; opens_current=true".into(),
            diff,
        },
        VersionAssessment::Unknown { reason, .. } => FileTargetCheck::Unknown {
            current_state: "version=unknown; opens_current=true".into(),
            reason,
        },
    }
}

pub fn probe_directory(path: &Path, probe: &dyn FileProbe) -> CoreResult<Option<FileMetadata>> {
    match probe.probe(path)? {
        FileProbeResult::Missing => Ok(None),
        FileProbeResult::Present(metadata) if metadata.kind == FileKind::Directory => {
            Ok(Some(metadata))
        }
        FileProbeResult::Present(_) => Ok(None),
    }
}
