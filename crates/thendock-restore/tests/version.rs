use std::fs;
use std::path::Path;

use thendock_core::{CoreError, CoreResult, GitEvidence};
use thendock_restore::{
    assess_versioned_file, compare_version_evidence, evidence_content_hash, evidence_git_head,
    file_metadata_evidence, FileKind, FileMetadata, FileProbe, FileProbeResult, FileTargetCheck,
    ProbedVersion, SystemFileProbe, SystemVersionProbe, VersionAssessment, VersionProbe,
};

struct StaticFileProbe(FileProbeResult);

impl FileProbe for StaticFileProbe {
    fn probe(&self, _path: &Path) -> CoreResult<FileProbeResult> {
        Ok(self.0.clone())
    }
}

struct StaticVersionProbe(ProbedVersion);

impl VersionProbe for StaticVersionProbe {
    fn probe(&self, _path: &Path) -> CoreResult<ProbedVersion> {
        Ok(self.0.clone())
    }
}

struct ErrorVersionProbe;

impl VersionProbe for ErrorVersionProbe {
    fn probe(&self, _path: &Path) -> CoreResult<ProbedVersion> {
        Err(CoreError::Unavailable("synthetic probe error".into()))
    }
}

fn present_file(size: u64) -> StaticFileProbe {
    StaticFileProbe(FileProbeResult::Present(FileMetadata {
        kind: FileKind::File,
        size,
        modified_at: None,
    }))
}

#[test]
fn system_probes_detect_unchanged_changed_hash_and_missing_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("note.txt");
    fs::write(&path, "alpha").unwrap();

    let file_probe = SystemFileProbe;
    let version_probe = SystemVersionProbe::new().with_content_hash(true);
    let first = version_probe.probe(&path).unwrap();
    let metadata = first.metadata.clone().unwrap();
    assert_eq!(first.content_hash.as_ref().unwrap().kind, "content_hash");
    let check = assess_versioned_file(&path, Some(&metadata), None, &file_probe, &version_probe);
    assert!(matches!(check, FileTargetCheck::Unchanged { .. }));

    fs::write(&path, "bravo-longer").unwrap();
    let second = version_probe.probe(&path).unwrap();
    let assessment = compare_version_evidence(Some(&metadata), None, &second);
    let VersionAssessment::Changed { diff } = assessment else {
        panic!("expected changed file version");
    };
    assert!(diff.changed);
    assert!(diff.previous.is_some());
    assert!(diff.current.is_some());
    assert!(diff.summary.contains("current on-disk version"));
    assert!(diff.summary.contains("nothing is overwritten"));
    assert!(matches!(
        assess_versioned_file(&path, Some(&metadata), None, &file_probe, &version_probe),
        FileTargetCheck::Changed { .. }
    ));

    fs::write(&path, "12345").unwrap();
    let hash_old = version_probe.probe(&path).unwrap().content_hash.unwrap();
    fs::write(&path, "abcde").unwrap();
    let hash_new = version_probe.probe(&path).unwrap();
    let hash_assessment = compare_version_evidence(Some(&hash_old), None, &hash_new);
    assert!(matches!(
        hash_assessment,
        VersionAssessment::Changed { diff } if diff.summary.contains("content hash changed")
    ));

    fs::remove_file(&path).unwrap();
    assert_eq!(file_probe.probe(&path).unwrap(), FileProbeResult::Missing);
    assert!(matches!(
        assess_versioned_file(&path, Some(&metadata), None, &file_probe, &version_probe),
        FileTargetCheck::Missing
    ));
}

#[test]
fn git_head_is_checked_when_historical_commit_exists() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    fs::create_dir_all(repo.join(".git/refs/heads")).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let first_commit = "1111111111111111111111111111111111111111";
    let second_commit = "2222222222222222222222222222222222222222";
    fs::write(
        repo.join(".git/refs/heads/main"),
        format!("{first_commit}\n"),
    )
    .unwrap();
    let file = repo.join("main.rs");
    fs::write(&file, "fn main() {}\n").unwrap();

    let probe = SystemVersionProbe::new()
        .with_content_hash(false)
        .with_git(true);
    let first = probe.probe(&file).unwrap();
    let git_head = first.git_head.clone().expect("git head evidence");
    assert_eq!(git_head.value, first_commit);
    let historical_git = GitEvidence {
        commit: Some(first_commit.into()),
        ..GitEvidence::default()
    };
    assert!(matches!(
        compare_version_evidence(
            Some(&first.metadata.clone().unwrap()),
            Some(&historical_git),
            &first
        ),
        VersionAssessment::Unchanged { .. }
    ));

    fs::write(
        repo.join(".git/refs/heads/main"),
        format!("{second_commit}\n"),
    )
    .unwrap();
    let second = probe.probe(&file).unwrap();
    let assessment = compare_version_evidence(Some(&git_head), Some(&historical_git), &second);
    assert!(matches!(
        assessment,
        VersionAssessment::Changed { diff } if diff.summary.contains("Git HEAD changed")
    ));
}

#[test]
fn missing_metadata_is_unknown_with_conservative_wording() {
    let file_probe = present_file(10);
    let version_probe = StaticVersionProbe(ProbedVersion::default());
    let check = assess_versioned_file(
        Path::new("synthetic.txt"),
        None,
        None,
        &file_probe,
        &version_probe,
    );
    let FileTargetCheck::Unknown {
        reason,
        current_state,
    } = check
    else {
        panic!("expected unknown version state");
    };
    assert!(current_state.contains("version=unknown"));
    assert!(reason.contains("No version metadata"));
    assert!(reason.contains("current on-disk version"));
    assert!(reason.contains("never overwrite"));

    let history = evidence_content_hash(
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    let check = assess_versioned_file(
        Path::new("synthetic.txt"),
        Some(&history),
        None,
        &file_probe,
        &StaticVersionProbe(ProbedVersion::default()),
    );
    assert!(matches!(
        check,
        FileTargetCheck::Unknown { reason, .. }
            if reason.contains("unknown") && reason.contains("content_hash")
    ));

    let probe_error = assess_versioned_file(
        Path::new("synthetic.txt"),
        Some(&history),
        None,
        &file_probe,
        &ErrorVersionProbe,
    );
    assert!(matches!(probe_error, FileTargetCheck::Unknown { .. }));
}

#[test]
fn canonical_evidence_constructors_are_comparable() {
    let metadata = FileMetadata {
        kind: FileKind::File,
        size: 42,
        modified_at: None,
    };
    let old = file_metadata_evidence(&metadata);
    let mut changed_metadata = metadata.clone();
    changed_metadata.size = 43;
    let new = ProbedVersion {
        metadata: Some(file_metadata_evidence(&changed_metadata)),
        ..ProbedVersion::default()
    };
    assert!(matches!(
        compare_version_evidence(Some(&old), None, &new),
        VersionAssessment::Changed { .. }
    ));
    let git = evidence_git_head("abcdef0123456789", Some("refs/heads/main"));
    assert_eq!(git.kind, "git_head");
    let hash = evidence_content_hash("abc");
    assert_eq!(hash.value, "sha256:abc");
}
