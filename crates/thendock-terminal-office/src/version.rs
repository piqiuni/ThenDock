use serde_json::Value;
use thendock_core::{Timestamp, VersionDiff, VersionEvidence};

use crate::probe::FileMetadata;

pub fn file_metadata_version_evidence(
    metadata: &FileMetadata,
    observed_at: Option<Timestamp>,
) -> VersionEvidence {
    VersionEvidence {
        kind: "file_metadata".to_owned(),
        value: metadata_version_value(metadata),
        detail: Some("size; mtime_ms; optional content hash".to_owned()),
        observed_at,
    }
}

pub fn metadata_version_value(metadata: &FileMetadata) -> String {
    let mtime = metadata
        .modified_ms
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unknown".to_owned());
    let mut value = format!("size={};mtime_ms={mtime}", metadata.size);
    if let Some(hash) = &metadata.content_hash {
        value.push_str(";hash=");
        value.push_str(hash);
    }
    value
}

pub fn compare_file_version(
    previous: Option<&VersionEvidence>,
    metadata: &FileMetadata,
    current_file_version: Option<&str>,
) -> VersionDiff {
    let metadata_evidence = file_metadata_version_evidence(metadata, None);
    let Some(previous) = previous else {
        return VersionDiff {
            changed: true,
            previous: None,
            current: Some(metadata_evidence),
            summary: "No historical version evidence was recorded; the current version will be opened without modification.".to_owned(),
        };
    };
    let current = current_evidence_for(previous, current_file_version, metadata_evidence);
    match compare_previous(previous, metadata, current_file_version) {
        Comparison::Same => VersionDiff {
            changed: false,
            previous: Some(previous.clone()),
            current: Some(current),
            summary: "Document matches the recorded version evidence.".to_owned(),
        },
        Comparison::Changed(summary) => VersionDiff {
            changed: true,
            previous: Some(previous.clone()),
            current: Some(current),
            summary: format!(
                "{summary}; the current version will be opened without modification."
            ),
        },
        Comparison::Unverified => VersionDiff {
            changed: true,
            previous: Some(previous.clone()),
            current: Some(current),
            summary: "Document version could not be verified against the recorded evidence; the current version will be opened without modification.".to_owned(),
        },
    }
}

fn current_evidence_for(
    previous: &VersionEvidence,
    current_file_version: Option<&str>,
    fallback: VersionEvidence,
) -> VersionEvidence {
    if previous.kind.eq_ignore_ascii_case("file_version") {
        if let Some(version) = current_file_version {
            return VersionEvidence {
                kind: "file_version".to_owned(),
                value: version.to_owned(),
                detail: None,
                observed_at: None,
            };
        }
    }
    fallback
}

enum Comparison {
    Same,
    Changed(&'static str),
    Unverified,
}

fn compare_previous(
    previous: &VersionEvidence,
    metadata: &FileMetadata,
    current_file_version: Option<&str>,
) -> Comparison {
    let kind = previous.kind.to_ascii_lowercase();
    if matches!(kind.as_str(), "content_hash" | "sha256" | "hash") {
        return match &metadata.content_hash {
            Some(current) if current.eq_ignore_ascii_case(previous.value.trim()) => {
                Comparison::Same
            }
            Some(_) => {
                Comparison::Changed("Document content hash differs from the recorded version")
            }
            None => Comparison::Unverified,
        };
    }
    if matches!(kind.as_str(), "file_version" | "document_version") {
        return match current_file_version {
            Some(current) if current.trim() == previous.value.trim() => Comparison::Same,
            Some(_) => {
                Comparison::Changed("Document file version differs from the recorded version")
            }
            None => Comparison::Unverified,
        };
    }
    if matches!(kind.as_str(), "file_size" | "size") {
        return match previous.value.trim().parse::<u64>() {
            Ok(size) if size == metadata.size => Comparison::Same,
            Ok(_) => Comparison::Changed("Document size differs from the recorded version"),
            Err(_) => Comparison::Unverified,
        };
    }
    if matches!(kind.as_str(), "file_mtime" | "file_modified" | "mtime") {
        return match (previous.value.trim().parse::<i64>(), metadata.modified_ms) {
            (Ok(recorded), Some(current)) if recorded == current => Comparison::Same,
            (Ok(_), Some(_)) => {
                Comparison::Changed("Document modification time differs from the recorded version")
            }
            _ => Comparison::Unverified,
        };
    }
    if kind == "file_metadata" || kind == "file" {
        if previous.value.trim() == metadata_version_value(metadata) {
            return Comparison::Same;
        }
        if let Some(comparable) = parse_metadata_evidence(&previous.value) {
            let mut compared = false;
            if let Some(size) = comparable.size {
                compared = true;
                if size != metadata.size {
                    return Comparison::Changed("Document size differs from the recorded version");
                }
            }
            if let Some(mtime) = comparable.mtime_ms {
                compared = true;
                match metadata.modified_ms {
                    Some(current) if current == mtime => {}
                    Some(_) => {
                        return Comparison::Changed(
                            "Document modification time differs from the recorded version",
                        );
                    }
                    None => return Comparison::Unverified,
                }
            }
            if let Some(recorded_hash) = comparable.hash {
                compared = true;
                match &metadata.content_hash {
                    Some(current) if current.eq_ignore_ascii_case(&recorded_hash) => {}
                    Some(_) => {
                        return Comparison::Changed(
                            "Document content hash differs from the recorded version",
                        );
                    }
                    None => return Comparison::Unverified,
                }
            }
            if compared {
                return Comparison::Same;
            }
        }
        if let Some(current_hash) = &metadata.content_hash {
            if is_likely_hash(previous.value.trim())
                && previous.value.trim().eq_ignore_ascii_case(current_hash)
            {
                return Comparison::Same;
            }
        }
    }
    Comparison::Unverified
}

struct ComparableMetadata {
    size: Option<u64>,
    mtime_ms: Option<i64>,
    hash: Option<String>,
}

fn parse_metadata_evidence(value: &str) -> Option<ComparableMetadata> {
    let value = value.trim();
    let mut comparable = ComparableMetadata {
        size: None,
        mtime_ms: None,
        hash: None,
    };
    for part in value.split(';') {
        let Some((key, raw)) = part.split_once('=') else {
            continue;
        };
        let raw = raw.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "size" | "len" => comparable.size = raw.parse().ok(),
            "mtime_ms" | "modified_ms" => comparable.mtime_ms = raw.parse().ok(),
            "hash" | "sha256" | "content_hash" if !raw.is_empty() => {
                comparable.hash = Some(raw.to_owned());
            }
            _ => {}
        }
    }
    if comparable.size.is_some() || comparable.mtime_ms.is_some() || comparable.hash.is_some() {
        return Some(comparable);
    }
    let json: Value = serde_json::from_str(value).ok()?;
    let object = json.as_object()?;
    comparable.size = ["size", "len"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_u64));
    comparable.mtime_ms = ["mtime_ms", "modified_ms", "mtime"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_i64));
    comparable.hash = ["hash", "sha256", "content_hash"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str).map(str::to_owned));
    if comparable.size.is_some() || comparable.mtime_ms.is_some() || comparable.hash.is_some() {
        Some(comparable)
    } else {
        None
    }
}

fn is_likely_hash(value: &str) -> bool {
    (32..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
