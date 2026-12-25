//! Pure-Rust, zero-subprocess Git and file-version metadata enrichment.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use thendock_core::{GitEvidence, RestoreTarget, Timestamp, VersionEvidence};

/// Files larger than this limit record size/mtime metadata instead of computing
/// an inline SHA-256 content hash during foreground polling.
pub const DEFAULT_MAX_INLINE_HASH_BYTES: u64 = 2 * 1024 * 1024;

const MAX_ANCESTOR_DEPTH: usize = 16;
const MAX_SMALL_GIT_FILE_BYTES: u64 = 4096;
const MAX_PACKED_REFS_BYTES: u64 = 1024 * 1024;
const HASH_BUFFER_BYTES: usize = 8192;
const CACHE_TTL: Duration = Duration::from_secs(15);
const MAX_CACHE_ENTRIES: usize = 64;

fn is_unc_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.starts_with("\\\\") || text.starts_with("//")
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut text = String::new();
    file.take(max_bytes).read_to_string(&mut text).ok()?;
    Some(text)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        out
    }
}

fn resolve_relative_to(base: &Path, target: &str) -> PathBuf {
    let raw = Path::new(target.trim());
    if raw.is_absolute() {
        normalize_path(raw)
    } else {
        normalize_path(&base.join(raw))
    }
}

fn is_hex_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_loose_ref(dir: &Path, ref_name: &str) -> Option<String> {
    if ref_name.contains("..") || ref_name.starts_with('/') || ref_name.starts_with('\\') {
        return None;
    }
    let candidate = dir.join(ref_name);
    let content = read_bounded_utf8(&candidate, MAX_SMALL_GIT_FILE_BYTES)?;
    let trimmed = content.trim();
    is_hex_oid(trimmed).then(|| trimmed.to_ascii_lowercase())
}

fn read_packed_ref(commondir: &Path, ref_name: &str) -> Option<String> {
    let packed_path = commondir.join("packed-refs");
    let file = File::open(packed_path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_PACKED_REFS_BYTES {
        return None;
    }
    let reader = BufReader::new(file.take(MAX_PACKED_REFS_BYTES));
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        let mut parts = trimmed.splitn(2, ' ');
        let (Some(sha), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if name.trim() == ref_name && is_hex_oid(sha) {
            return Some(sha.to_ascii_lowercase());
        }
    }
    None
}

/// Probes the nearest enclosing Git repository or linked worktree purely from
/// filesystem `.git` metadata (never spawning `git.exe`).
pub fn probe_git_at(path: &Path) -> Option<GitEvidence> {
    if is_unc_path(path) {
        return None;
    }
    let start_dir = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };

    let mut current = Some(start_dir.as_path());
    let mut depth = 0_usize;
    let mut found: Option<(PathBuf, PathBuf)> = None;
    while let Some(dir) = current {
        if depth > MAX_ANCESTOR_DEPTH {
            break;
        }
        let dot_git = dir.join(".git");
        if dot_git.exists() {
            found = Some((normalize_path(dir), dot_git));
            break;
        }
        current = dir.parent();
        depth += 1;
    }
    let (worktree_root, dot_git) = found?;

    let (gitdir, commondir, repo_root) = if dot_git.is_dir() {
        let normalized = normalize_path(&dot_git);
        (normalized.clone(), normalized, worktree_root.clone())
    } else if dot_git.is_file() {
        let text = read_bounded_utf8(&dot_git, MAX_SMALL_GIT_FILE_BYTES)?;
        let line = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))?;
        let gitdir = resolve_relative_to(&worktree_root, line);
        if !gitdir.is_dir() {
            return None;
        }
        let commondir_file = gitdir.join("commondir");
        if let Some(common_text) = read_bounded_utf8(&commondir_file, MAX_SMALL_GIT_FILE_BYTES) {
            let common_rel = common_text.lines().next().unwrap_or_default().trim();
            if !common_rel.is_empty() {
                let commondir = resolve_relative_to(&gitdir, common_rel);
                let repo_root = commondir
                    .parent()
                    .map(normalize_path)
                    .unwrap_or_else(|| worktree_root.clone());
                (gitdir, commondir, repo_root)
            } else {
                (gitdir.clone(), gitdir, worktree_root.clone())
            }
        } else {
            (gitdir.clone(), gitdir, worktree_root.clone())
        }
    } else {
        return None;
    };

    let head_text = read_bounded_utf8(&gitdir.join("HEAD"), MAX_SMALL_GIT_FILE_BYTES)?;
    let head = head_text.trim();
    let (branch, commit) = if let Some(ref_name) = head.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        let branch = ref_name
            .strip_prefix("refs/heads/")
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let commit = read_loose_ref(&gitdir, ref_name)
            .or_else(|| read_loose_ref(&commondir, ref_name))
            .or_else(|| read_packed_ref(&commondir, ref_name));
        (branch, commit)
    } else if is_hex_oid(head) {
        (None, Some(head.to_ascii_lowercase()))
    } else {
        (None, None)
    };

    Some(GitEvidence {
        repository: Some(repo_root.to_string_lossy().into_owned()),
        branch,
        worktree: Some(worktree_root.to_string_lossy().into_owned()),
        commit,
    })
}

/// Captures file version metadata for a regular local file. Files within
/// `max_hash_bytes` include a streaming SHA-256 content hash; larger files
/// record size and modification time without reading their full contents.
pub fn probe_file_version_at(
    path: &Path,
    now: Timestamp,
    max_hash_bytes: u64,
) -> Option<VersionEvidence> {
    if is_unc_path(path) {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = meta.len();
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|mtime| mtime.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    if size <= max_hash_bytes {
        let mut file = File::open(path).ok()?;
        let mut hasher = Sha256::new();
        let mut buf = [0_u8; HASH_BUFFER_BYTES];
        loop {
            let read = file.read(&mut buf).ok()?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        let hex = hex_lower(&hasher.finalize());
        Some(VersionEvidence {
            kind: "content_hash".to_owned(),
            value: format!("sha256:{hex}"),
            detail: Some(format!("size={size};mtime_ms={mtime_ms}")),
            observed_at: Some(now),
        })
    } else {
        Some(VersionEvidence {
            kind: "file_metadata".to_owned(),
            value: format!("size={size};mtime_ms={mtime_ms}"),
            detail: Some("exceeds_inline_hash_limit".to_owned()),
            observed_at: Some(now),
        })
    }
}

fn dir_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return None;
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// Derives a concise project label from observed Git metadata or workspace path.
pub fn derive_project_name(
    git: Option<&GitEvidence>,
    restore: Option<&RestoreTarget>,
) -> Option<String> {
    if let Some(git) = git {
        if let Some(name) = git.worktree.as_deref().and_then(dir_basename) {
            return Some(name);
        }
        if let Some(name) = git.repository.as_deref().and_then(dir_basename) {
            return Some(name);
        }
    }
    if let Some(restore) = restore {
        if let Some(name) = restore.workspace_root.as_deref().and_then(dir_basename) {
            return Some(name);
        }
        if matches!(restore.kind.as_str(), "workspace" | "directory") {
            if let Some(name) = dir_basename(&restore.value) {
                return Some(name);
            }
        }
    }
    None
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct GitVersionEnricher {
    git_cache: HashMap<PathBuf, (Instant, Option<GitEvidence>)>,
    version_cache: HashMap<PathBuf, (Instant, Option<VersionEvidence>)>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl GitVersionEnricher {
    pub(crate) fn new() -> Self {
        Self {
            git_cache: HashMap::new(),
            version_cache: HashMap::new(),
        }
    }

    pub(crate) fn enrich(
        &mut self,
        restore: &RestoreTarget,
        now: Timestamp,
    ) -> (Option<String>, Option<VersionEvidence>, Option<GitEvidence>) {
        if !matches!(
            restore.kind.as_str(),
            "workspace" | "file" | "office_document" | "creative_project" | "directory"
        ) {
            return (None, None, None);
        }
        let target_path = PathBuf::from(&restore.value);
        if is_unc_path(&target_path) {
            let project = derive_project_name(None, Some(restore));
            return (project, None, None);
        }
        let git_probe_path = restore
            .workspace_root
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| !is_unc_path(p) && p.exists())
            .unwrap_or_else(|| target_path.clone());
        let mono_now = Instant::now();
        let git = self.cached_git(&git_probe_path, mono_now);
        let version = if matches!(
            restore.kind.as_str(),
            "file" | "office_document" | "creative_project"
        ) {
            self.cached_version(&target_path, now, mono_now)
        } else {
            None
        };
        let project = derive_project_name(git.as_ref(), Some(restore));
        (project, version, git)
    }

    fn cached_git(&mut self, path: &Path, mono_now: Instant) -> Option<GitEvidence> {
        if let Some((stored_at, cached)) = self.git_cache.get(path) {
            if mono_now.duration_since(*stored_at) < CACHE_TTL {
                return cached.clone();
            }
        }
        let value = probe_git_at(path);
        if self.git_cache.len() >= MAX_CACHE_ENTRIES {
            self.git_cache.clear();
        }
        self.git_cache
            .insert(path.to_path_buf(), (mono_now, value.clone()));
        value
    }

    fn cached_version(
        &mut self,
        path: &Path,
        now: Timestamp,
        mono_now: Instant,
    ) -> Option<VersionEvidence> {
        if let Some((stored_at, cached)) = self.version_cache.get(path) {
            if mono_now.duration_since(*stored_at) < CACHE_TTL {
                return cached.clone();
            }
        }
        let value = probe_file_version_at(path, now, DEFAULT_MAX_INLINE_HASH_BYTES);
        if self.version_cache.len() >= MAX_CACHE_ENTRIES {
            self.version_cache.clear();
        }
        self.version_cache
            .insert(path.to_path_buf(), (mono_now, value.clone()));
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "thendock-git-version-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_time() -> Timestamp {
        Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap()
    }

    #[test]
    fn probes_standard_repo_loose_ref_packed_ref_and_detached_head() {
        let temp = TestDir::new("std");
        let repo = temp.path().join("alpha-repo");
        let gitdir = repo.join(".git");
        let heads = gitdir.join("refs/heads/feat");
        fs::create_dir_all(&heads).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        let file = repo.join("src/main.rs");
        fs::write(&file, b"fn main() {}\n").unwrap();

        let sha_loose = "0123456789abcdef0123456789abcdef01234567";
        fs::write(gitdir.join("HEAD"), "ref: refs/heads/feat/test\n").unwrap();
        fs::write(heads.join("test"), format!("{sha_loose}\n")).unwrap();

        let git = probe_git_at(&file).expect("loose ref git evidence");
        assert_eq!(git.branch.as_deref(), Some("feat/test"));
        assert_eq!(git.commit.as_deref(), Some(sha_loose));
        assert_eq!(git.repository, git.worktree);
        assert_eq!(
            derive_project_name(Some(&git), None).as_deref(),
            Some("alpha-repo")
        );

        // Packed ref fallback.
        fs::remove_file(heads.join("test")).unwrap();
        let sha_packed = "fedcba9876543210fedcba9876543210fedcba98";
        fs::write(
            gitdir.join("packed-refs"),
            format!("# pack-refs with: peeled\n{sha_packed} refs/heads/feat/test\n"),
        )
        .unwrap();
        let packed = probe_git_at(&file).expect("packed ref git evidence");
        assert_eq!(packed.branch.as_deref(), Some("feat/test"));
        assert_eq!(packed.commit.as_deref(), Some(sha_packed));

        // Detached HEAD.
        let sha_detached = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        fs::write(gitdir.join("HEAD"), format!("{sha_detached}\n")).unwrap();
        let detached = probe_git_at(&file).expect("detached git evidence");
        assert_eq!(detached.branch, None);
        assert_eq!(detached.commit.as_deref(), Some(sha_detached));
    }

    #[test]
    fn probes_linked_worktree_distinguishing_repository_and_worktree() {
        let temp = TestDir::new("wt");
        let main_repo = temp.path().join("main-repo");
        let commondir = main_repo.join(".git");
        let wt_admin = commondir.join("worktrees/wt-feature");
        let wt_dir = temp.path().join("wt-feature");
        fs::create_dir_all(commondir.join("refs/heads")).unwrap();
        fs::create_dir_all(&wt_admin).unwrap();
        fs::create_dir_all(wt_dir.join("crates")).unwrap();

        let sha = "1111111111111111111111111111111111111111";
        fs::write(commondir.join("refs/heads/feature-x"), format!("{sha}\n")).unwrap();
        fs::write(wt_admin.join("commondir"), "../..\n").unwrap();
        fs::write(wt_admin.join("HEAD"), "ref: refs/heads/feature-x\n").unwrap();
        fs::write(
            wt_dir.join(".git"),
            format!("gitdir: {}\n", wt_admin.display()),
        )
        .unwrap();

        let git = probe_git_at(&wt_dir.join("crates")).expect("linked worktree git evidence");
        assert_eq!(git.branch.as_deref(), Some("feature-x"));
        assert_eq!(git.commit.as_deref(), Some(sha));
        assert_ne!(git.repository, git.worktree);
        assert_eq!(
            git.worktree.as_deref().and_then(dir_basename).as_deref(),
            Some("wt-feature")
        );
        assert_eq!(
            git.repository.as_deref().and_then(dir_basename).as_deref(),
            Some("main-repo")
        );
    }

    #[test]
    fn file_version_hashes_small_files_skips_large_hashes_and_ignores_missing_or_unc() {
        let temp = TestDir::new("ver");
        let small = temp.path().join("note.txt");
        fs::write(&small, b"hello thendock").unwrap();
        let now = sample_time();

        let hashed = probe_file_version_at(&small, now, 1024).expect("small file version");
        assert_eq!(hashed.kind, "content_hash");
        assert!(hashed.value.starts_with("sha256:"));
        assert_eq!(hashed.observed_at, Some(now));

        let large = probe_file_version_at(&small, now, 4).expect("large file metadata");
        assert_eq!(large.kind, "file_metadata");
        assert!(large.value.starts_with("size=14;mtime_ms="));
        assert_eq!(large.detail.as_deref(), Some("exceeds_inline_hash_limit"));

        assert!(probe_file_version_at(&temp.path().join("missing.txt"), now, 1024).is_none());
        assert!(probe_git_at(Path::new(r"\\server\share\repo")).is_none());
        assert!(probe_file_version_at(Path::new(r"\\server\share\file.txt"), now, 1024).is_none());
    }
}
