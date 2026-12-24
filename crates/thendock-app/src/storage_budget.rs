use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use chrono::Duration as ChronoDuration;
use thendock_core::Timestamp;
use thendock_resource::ResourceBudgets;

pub(crate) const DEFAULT_STORAGE_SAMPLE_TTL: Duration = Duration::from_secs(30);
const MAX_WALK_DEPTH: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StorageUsageSample {
    pub used_bytes: u64,
    pub disk_free_bytes: u64,
    pub monthly_budget_bytes: u64,
    pub disk_reserve_bytes: u64,
    pub monthly_budget_exceeded: bool,
    pub low_disk: bool,
    pub budget_exhausted: bool,
}

/// Cached, bounded disk-usage and free-space probe for ThenDock's `data_dir`.
pub(crate) struct StorageBudgetMonitor {
    data_dir: PathBuf,
    monthly_budget_bytes: AtomicU64,
    disk_reserve_bytes: u64,
    cache_ttl: ChronoDuration,
    cache: Mutex<Option<(Timestamp, StorageUsageSample)>>,
}

impl StorageBudgetMonitor {
    pub(crate) fn new(data_dir: impl Into<PathBuf>, budgets: &ResourceBudgets) -> Self {
        Self::with_limits(
            data_dir,
            budgets.monthly_storage_bytes,
            budgets.disk_reserve_bytes,
            DEFAULT_STORAGE_SAMPLE_TTL,
        )
    }

    pub(crate) fn with_limits(
        data_dir: impl Into<PathBuf>,
        monthly_budget_bytes: u64,
        disk_reserve_bytes: u64,
        cache_ttl: Duration,
    ) -> Self {
        let ttl = ChronoDuration::from_std(cache_ttl).unwrap_or_else(|_| {
            ChronoDuration::seconds(DEFAULT_STORAGE_SAMPLE_TTL.as_secs() as i64)
        });
        Self {
            data_dir: data_dir.into(),
            monthly_budget_bytes: AtomicU64::new(monthly_budget_bytes),
            disk_reserve_bytes,
            cache_ttl: ttl,
            cache: Mutex::new(None),
        }
    }

    pub(crate) fn set_monthly_budget_bytes(&self, bytes: u64) {
        self.monthly_budget_bytes.store(bytes, Ordering::Release);
        self.invalidate();
    }

    pub(crate) fn sample(&self, now: Timestamp) -> StorageUsageSample {
        {
            let guard = self
                .cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((cached_at, sample)) = *guard {
                if now >= cached_at && now - cached_at < self.cache_ttl {
                    return sample;
                }
            }
        }

        let used_bytes = directory_size_bytes(&self.data_dir, 0);
        let disk_free_bytes = query_disk_free_bytes(&self.data_dir);
        let monthly_budget_bytes = self.monthly_budget_bytes.load(Ordering::Acquire);
        let monthly_budget_exceeded = used_bytes >= monthly_budget_bytes;
        let low_disk = disk_free_bytes < self.disk_reserve_bytes;
        let sample = StorageUsageSample {
            used_bytes,
            disk_free_bytes,
            monthly_budget_bytes,
            disk_reserve_bytes: self.disk_reserve_bytes,
            monthly_budget_exceeded,
            low_disk,
            budget_exhausted: monthly_budget_exceeded || low_disk,
        };

        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some((now, sample));
        sample
    }

    pub(crate) fn invalidate(&self) {
        *self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

fn directory_size_bytes(path: &Path, depth: usize) -> u64 {
    if depth > MAX_WALK_DEPTH {
        return 0;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0_u64;
    for entry in entries.flatten() {
        let entry_path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            continue;
        }
        if metadata.is_file() {
            total = total.saturating_add(metadata.len());
        } else if metadata.is_dir() {
            total = total.saturating_add(directory_size_bytes(&entry_path, depth + 1));
        }
    }
    total
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
fn query_disk_free_bytes(path: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let candidate = if path.exists() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let wide: Vec<u16> = candidate
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_bytes_available = 0_u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_bytes_available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        free_bytes_available
    } else {
        u64::MAX
    }
}

#[cfg(not(windows))]
fn query_disk_free_bytes(_path: &Path) -> u64 {
    u64::MAX
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn t0() -> Timestamp {
        Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0)
            .single()
            .expect("valid timestamp")
    }

    #[test]
    fn budget_monitor_detects_limit_caches_and_recovers_on_invalidate() {
        let temp = tempfile::tempdir().expect("temp dir");
        let blobs = temp.path().join("blobs");
        fs::create_dir_all(&blobs).expect("blobs dir");
        let file = blobs.join("sample.bin");
        fs::write(&file, vec![1_u8; 4096]).expect("write blob");

        let monitor =
            StorageBudgetMonitor::with_limits(temp.path(), 2048, 0, Duration::from_secs(30));
        let now = t0();
        let initial = monitor.sample(now);
        assert!(initial.used_bytes >= 4096);
        assert!(initial.monthly_budget_exceeded);
        assert!(!initial.low_disk);
        assert!(initial.budget_exhausted);

        // Delete file: cached sample remains exhausted until TTL or invalidate().
        fs::remove_file(&file).expect("remove blob");
        let cached = monitor.sample(now + ChronoDuration::seconds(5));
        assert!(cached.budget_exhausted);

        monitor.invalidate();
        let refreshed = monitor.sample(now + ChronoDuration::seconds(6));
        assert_eq!(refreshed.used_bytes, 0);
        assert!(!refreshed.monthly_budget_exceeded);
        assert!(!refreshed.budget_exhausted);

        // After TTL, new writes are detected automatically.
        fs::write(&file, vec![2_u8; 3000]).expect("rewrite blob");
        let after_ttl = monitor.sample(now + ChronoDuration::seconds(40));
        assert!(after_ttl.monthly_budget_exceeded);
        assert!(after_ttl.budget_exhausted);
    }

    #[test]
    fn budget_monitor_flags_low_disk_reserve() {
        let temp = tempfile::tempdir().expect("temp dir");
        let monitor = StorageBudgetMonitor::with_limits(
            temp.path(),
            u64::MAX,
            u64::MAX,
            Duration::from_secs(30),
        );
        let sample = monitor.sample(t0());
        assert!(!sample.monthly_budget_exceeded);
        #[cfg(windows)]
        {
            assert!(sample.low_disk);
            assert!(sample.budget_exhausted);
        }
    }
}
