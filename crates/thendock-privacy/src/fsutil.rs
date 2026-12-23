use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(windows)]
use std::time::Duration;

use thendock_core::{CoreError, CoreResult};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn random_id(bytes: usize) -> CoreResult<String> {
    let mut buffer = vec![0_u8; bytes];
    getrandom::getrandom(&mut buffer)
        .map_err(|_| CoreError::Unavailable("random_source_unavailable".into()))?;
    Ok(hex::encode(buffer))
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> CoreResult<()> {
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| CoreError::InvalidInput("invalid_output_path".into()))?;
    let parent = path
        .parent()
        .filter(|value| !value.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let suffix = random_id(8)?;
    let temp_path = parent.join(format!(".{file_name}.{sequence}.{suffix}.tmp"));
    let result = write_and_replace(&temp_path, path, bytes);
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

/// Reads a record without treating an in-flight atomic replacement as corruption.
pub(crate) fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        read_file_with(
            || fs::read(path),
            std::thread::sleep,
            WINDOWS_IO_RETRY_POLICY,
        )
    }
    #[cfg(not(windows))]
    {
        fs::read(path)
    }
}

fn write_and_replace(temp_path: &Path, destination: &Path, bytes: &[u8]) -> CoreResult<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp_path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    replace_file(temp_path, destination)?;
    Ok(())
}

#[cfg(windows)]
const WINDOWS_IO_RETRY_POLICY: IoRetryPolicy = IoRetryPolicy {
    max_attempts: 12,
    initial_backoff: Duration::from_millis(2),
    max_backoff: Duration::from_millis(40),
};

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let wide =
        |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() };
    let source = wide(source);
    let destination = wide(destination);
    let flags = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
    retry_windows_io(
        || {
            let moved = unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), flags) };
            if moved == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        },
        std::thread::sleep,
        WINDOWS_IO_RETRY_POLICY,
        is_transient_windows_io_error,
    )
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
struct IoRetryPolicy {
    max_attempts: u32,
    initial_backoff: Duration,
    max_backoff: Duration,
}

#[cfg(windows)]
fn retry_windows_io<T, F, S, R>(
    mut operation: F,
    mut sleep: S,
    policy: IoRetryPolicy,
    retryable: R,
) -> io::Result<T>
where
    F: FnMut() -> io::Result<T>,
    S: FnMut(Duration),
    R: Fn(&io::Error) -> bool,
{
    assert!(policy.max_attempts > 0, "I/O retry limit must be non-zero");
    let mut delay = policy.initial_backoff.min(policy.max_backoff);
    for attempt in 1..=policy.max_attempts {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if attempt < policy.max_attempts && retryable(&error) => {
                sleep(delay);
                delay = delay
                    .checked_mul(2)
                    .map(|next| next.min(policy.max_backoff))
                    .unwrap_or(policy.max_backoff);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("the final I/O attempt must return success or an error")
}

#[cfg(windows)]
fn read_file_with<R, S>(read: R, sleep: S, policy: IoRetryPolicy) -> io::Result<Vec<u8>>
where
    R: FnMut() -> io::Result<Vec<u8>>,
    S: FnMut(Duration),
{
    retry_windows_io(read, sleep, policy, is_transient_windows_io_error)
}

#[cfg(windows)]
fn is_transient_windows_io_error(error: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
    };

    matches!(
        error.raw_os_error(),
        Some(code)
            if code == ERROR_ACCESS_DENIED as i32
                || code == ERROR_SHARING_VIOLATION as i32
                || code == ERROR_LOCK_VIOLATION as i32
    )
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn short_policy(max_attempts: u32) -> IoRetryPolicy {
        IoRetryPolicy {
            max_attempts,
            initial_backoff: Duration::from_millis(2),
            max_backoff: Duration::from_millis(8),
        }
    }

    #[test]
    fn transient_windows_replace_errors_back_off_and_succeed_with_bounded_sleeps() {
        let mut failures = VecDeque::from([
            io::Error::from_raw_os_error(5),
            io::Error::from_raw_os_error(32),
            io::Error::from_raw_os_error(33),
        ]);
        let mut calls = 0;
        let mut sleeps = Vec::new();
        retry_windows_io(
            || {
                calls += 1;
                failures.pop_front().map_or(Ok(()), Err)
            },
            |delay| sleeps.push(delay),
            short_policy(5),
            is_transient_windows_io_error,
        )
        .expect("transient replace errors should recover");

        assert_eq!(calls, 4);
        assert_eq!(
            sleeps,
            vec![
                Duration::from_millis(2),
                Duration::from_millis(4),
                Duration::from_millis(8)
            ]
        );
    }

    #[test]
    fn non_retryable_windows_replace_error_fails_immediately() {
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let error = retry_windows_io(
            || {
                calls += 1;
                Err::<(), io::Error>(io::Error::from_raw_os_error(2))
            },
            |delay| sleeps.push(delay),
            short_policy(5),
            is_transient_windows_io_error,
        )
        .expect_err("non-retryable errors must be returned");

        assert_eq!(error.raw_os_error(), Some(2));
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn exhausted_windows_replace_retries_return_last_error_without_waiting_forever() {
        let its_policy = IoRetryPolicy {
            max_attempts: 12,
            initial_backoff: Duration::from_millis(2),
            max_backoff: Duration::from_millis(40),
        };
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let error = retry_windows_io(
            || {
                calls += 1;
                Err::<(), io::Error>(io::Error::from_raw_os_error(5))
            },
            |delay| sleeps.push(delay),
            its_policy,
            is_transient_windows_io_error,
        )
        .expect_err("access-denied must remain visible after bounded retries");

        assert_eq!(error.raw_os_error(), Some(5));
        assert_eq!(calls, 12);
        assert_eq!(sleeps.len(), 11);
        assert!(sleeps
            .iter()
            .all(|delay| *delay <= Duration::from_millis(40)));
        assert_eq!(sleeps.last(), Some(&Duration::from_millis(40)));
    }

    #[test]
    fn transient_windows_read_errors_back_off_and_succeed_with_bounded_sleeps() {
        let mut failures = VecDeque::from([
            io::Error::from_raw_os_error(5),
            io::Error::from_raw_os_error(32),
            io::Error::from_raw_os_error(33),
        ]);
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let bytes = read_file_with(
            || {
                calls += 1;
                failures
                    .pop_front()
                    .map_or_else(|| Ok(vec![10, 20, 30]), Err)
            },
            |delay| sleeps.push(delay),
            short_policy(5),
        )
        .expect("transient read errors should recover");

        assert_eq!(bytes, vec![10, 20, 30]);
        assert_eq!(calls, 4);
        assert_eq!(
            sleeps,
            vec![
                Duration::from_millis(2),
                Duration::from_millis(4),
                Duration::from_millis(8)
            ]
        );
    }

    #[test]
    fn non_retryable_windows_read_error_fails_immediately() {
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let error = read_file_with(
            || {
                calls += 1;
                Err(io::Error::from_raw_os_error(2))
            },
            |delay| sleeps.push(delay),
            short_policy(5),
        )
        .expect_err("not-found must not be retried");

        assert_eq!(error.raw_os_error(), Some(2));
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn exhausted_windows_read_retries_return_last_error_without_waiting_forever() {
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let error = read_file_with(
            || {
                calls += 1;
                Err(io::Error::from_raw_os_error(32))
            },
            |delay| sleeps.push(delay),
            IoRetryPolicy {
                max_attempts: 12,
                initial_backoff: Duration::from_millis(2),
                max_backoff: Duration::from_millis(40),
            },
        )
        .expect_err("persistent sharing violations must remain visible");

        assert_eq!(error.raw_os_error(), Some(32));
        assert_eq!(calls, 12);
        assert_eq!(sleeps.len(), 11);
        assert!(sleeps
            .iter()
            .all(|delay| *delay <= Duration::from_millis(40)));
        assert_eq!(sleeps.last(), Some(&Duration::from_millis(40)));
    }

    #[test]
    fn locked_destination_fails_after_bounded_retries_without_damaging_old_file() {
        use std::os::windows::fs::OpenOptionsExt;

        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("consent.tdj");
        atomic_write(&path, b"old encrypted consent").expect("seed destination");
        let locked = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .expect("hold destination without delete sharing");

        let started = std::time::Instant::now();
        let error = atomic_write(&path, b"new encrypted consent")
            .expect_err("a held destination must not produce a false success");
        let elapsed = started.elapsed();
        let CoreError::Io(error) = error else {
            panic!("unexpected atomic write error: {error:?}");
        };
        assert!(matches!(error.raw_os_error(), Some(5 | 32 | 33)));
        assert!(
            elapsed >= Duration::from_millis(250),
            "bounded retries completed unexpectedly quickly: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(2), "retry bound too long");
        assert_eq!(
            fs::read_dir(directory.path()).expect("directory").count(),
            1,
            "failed replacement must remove its unique temporary file"
        );

        drop(locked);
        assert_eq!(
            fs::read(&path).expect("old destination remains readable after lock release"),
            b"old encrypted consent"
        );
        atomic_write(&path, b"new encrypted consent").expect("replace after lock released");
        assert_eq!(
            fs::read(&path).expect("new destination"),
            b"new encrypted consent"
        );
    }
}
