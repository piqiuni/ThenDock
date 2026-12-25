#![cfg(windows)]

use std::mem::{size_of, zeroed};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use thendock_app::{AppConfig, AppRuntime};
use thendock_core::VisualEvidence;
use thendock_ui::{OcrAction, OcrPhase, OcrStatus, OcrStatusProvider};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
    PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, OpenProcess, OpenThread, SuspendThread,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, THREAD_SUSPEND_RESUME,
};

const ENGLISH_FIXTURE: &[u8] = include_bytes!("fixtures/ocr-english.png");
const HELPER_DATA_ENV: &str = "THENDOCK_OCR_CRASH_HELPER_DATA";
const HELPER_PID_FILE_ENV: &str = "THENDOCK_OCR_CRASH_HELPER_PID_FILE";

#[test]
fn windows_production_ocr_reaps_worker_processes_across_timeout_cancel_and_crash() {
    let temp = TempDir::new().expect("temporary OCR worker directory");
    let config = AppConfig::isolated(temp.path().join("data"))
        .with_passphrase("synthetic-external-ocr-worker-passphrase", true)
        .with_ocr_worker_executable(env!("CARGO_BIN_EXE_thendock"))
        .with_ocr_worker_timeout(Duration::from_millis(400));
    let runtime = Arc::new(AppRuntime::open(config).expect("open external OCR runtime"));
    let provider = runtime.ocr();

    assert_eq!(provider.status().phase, OcrPhase::Disabled);
    assert!(
        worker_pids().is_empty(),
        "OCR must not start a worker before the module is enabled"
    );
    let prewarm = Command::new(env!("CARGO_BIN_EXE_thendock"))
        .arg("--thendock-internal-runtime-prewarm")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .expect("run internal runtime prewarm entry");
    assert!(prewarm.status.success(), "runtime prewarm entry failed");
    assert!(prewarm.stdout.is_empty(), "runtime prewarm wrote stdout");
    assert!(prewarm.stderr.is_empty(), "runtime prewarm wrote stderr");
    assert!(
        worker_pids().is_empty(),
        "runtime prewarm must not leave a child process"
    );
    // First CreateProcessW/CreatePipe use makes Windows retain three lazy
    // OS handles (EtwRegistration, Key, File). UI startup prewarms them before
    // module baselines; OCR cycles themselves must add zero threads or handles.
    let baseline_threads = process_thread_count();
    let baseline_handles = process_handle_count();

    for _ in 0..2 {
        provider
            .control(OcrAction::Enable)
            .expect("enable external OCR worker");
        let pid = wait_for_single_worker("enabled idle OCR worker");
        assert!(pid > 0);
        assert_eq!(worker_pids().len(), 1, "OCR must keep one worker process");
        provider
            .control(OcrAction::Disable)
            .expect("disable external OCR worker");
        wait_for_worker_count(0, "disabled OCR worker");
    }

    seed_evidence(
        &runtime,
        "ocr-external-english",
        ENGLISH_FIXTURE,
        960,
        320,
        0,
    );
    provider
        .control(OcrAction::Enable)
        .expect("enable OCR for real recognition");
    let recognition_available = wait_for_recognition(&provider);
    if recognition_available {
        let texts = runtime
            .store()
            .all_visual_evidence()
            .expect("read synthesized evidence");
        let recognized = texts
            .iter()
            .find(|evidence| evidence.id == "ocr-external-english")
            .and_then(|evidence| evidence.ocr_text.as_deref())
            .expect("external worker OCR text");
        assert!(
            recognized.to_ascii_uppercase().contains("HELLO DOCK 2026"),
            "unexpected external worker text: {recognized}"
        );
        assert!(runtime
            .store()
            .ocr_derived_ids()
            .expect("derived ids")
            .iter()
            .any(|id| id == "ocr-external-english"));
    }
    provider
        .control(OcrAction::Disable)
        .expect("disable OCR after recognition");
    wait_for_worker_count(0, "worker after recognition");

    if recognition_available {
        seed_batch(&runtime, "ocr-timeout", 24, 1_000);
        provider
            .control(OcrAction::Enable)
            .expect("enable OCR for timeout recovery");
        let timed_out_pid = wait_for_indexing_worker(&provider);
        suspend_process_threads(timed_out_pid);
        let status = wait_for_status(&provider, "OCR worker timeout", |status| {
            status.phase == OcrPhase::Error
                && status
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.contains("ocr_worker_timeout"))
        });
        assert_eq!(status.phase, OcrPhase::Error);
        wait_for_worker_count(0, "timed out OCR worker");

        provider
            .control(OcrAction::Enable)
            .expect("recreate OCR worker after timeout");
        let recovered_pid = wait_for_single_worker("OCR worker recreated after timeout");
        assert_ne!(recovered_pid, timed_out_pid);
        provider
            .control(OcrAction::Cancel)
            .expect("cancel recovered OCR pass");
        assert_eq!(provider.status().phase, OcrPhase::Cancelled);
        wait_for_worker_count(0, "cancelled recovered OCR worker");
        provider
            .control(OcrAction::Disable)
            .expect("disable OCR after timeout recovery");
        wait_for_worker_count(0, "disabled OCR after timeout recovery");

        seed_batch(&runtime, "ocr-cancel", 24, 2_000);
        provider
            .control(OcrAction::Enable)
            .expect("enable OCR for in-flight cancellation");
        let cancelled_pid = wait_for_indexing_worker(&provider);
        suspend_process_threads(cancelled_pid);
        let started = Instant::now();
        let cancelled = provider
            .control(OcrAction::Cancel)
            .expect("cancel in-flight external OCR");
        assert_eq!(cancelled.phase, OcrPhase::Cancelled);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "cancelling a real OCR worker took {:?}",
            started.elapsed()
        );
        wait_for_worker_count(0, "canceled in-flight OCR worker");
        provider
            .control(OcrAction::Disable)
            .expect("disable OCR after cancellation");
        wait_for_worker_count(0, "disabled OCR after cancellation");

        seed_batch(&runtime, "ocr-crash", 24, 3_000);
        provider
            .control(OcrAction::Enable)
            .expect("enable OCR for crash recovery");
        let crashed_pid = wait_for_indexing_worker(&provider);
        terminate_process(crashed_pid);
        wait_for_worker_count(0, "crashed OCR worker");
        let crashed = wait_for_status(&provider, "OCR worker crash", |status| {
            status.phase == OcrPhase::Error
                && status
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.contains("ocr_worker_"))
        });
        assert_eq!(crashed.phase, OcrPhase::Error);

        provider
            .control(OcrAction::Enable)
            .expect("recreate OCR worker after crash");
        let recovered_after_crash = wait_for_single_worker("OCR worker recreated after crash");
        assert_ne!(recovered_after_crash, crashed_pid);
        provider
            .control(OcrAction::Disable)
            .expect("disable OCR after crash recovery");
        wait_for_worker_count(0, "disabled OCR after crash recovery");
    } else {
        eprintln!(
            "SKIPPED: no installed English OCR language pack; exercising idle worker crash recovery"
        );
        provider
            .control(OcrAction::Enable)
            .expect("enable OCR for idle crash recovery");
        let crashed_pid = wait_for_single_worker("idle OCR worker before crash");
        std::thread::sleep(Duration::from_millis(50));
        terminate_process(crashed_pid);
        wait_for_worker_count(0, "terminated idle OCR worker");
        provider
            .control(OcrAction::Enable)
            .expect("recreate idle OCR worker after crash");
        let recovered_pid = wait_for_single_worker("idle OCR worker after crash");
        assert_ne!(recovered_pid, crashed_pid);
        provider
            .control(OcrAction::Disable)
            .expect("disable recovered idle OCR worker");
        wait_for_worker_count(0, "disabled recovered idle OCR worker");
    }

    let resource_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let threads = process_thread_count();
        let handles = process_handle_count();
        if threads == baseline_threads && handles == baseline_handles {
            break;
        }
        assert!(
            Instant::now() < resource_deadline,
            "OCR enable/disable cycles leaked parent resources: \
             threads {threads} vs {baseline_threads}, handles {handles} vs {baseline_handles}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    drop(provider);
    drop(runtime);
    assert!(
        worker_pids().is_empty(),
        "dropping the runtime must leave no OCR worker process"
    );

    verify_parent_crash_reaps_worker(&temp);
}

fn wait_for_recognition(provider: &Arc<dyn OcrStatusProvider>) -> bool {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = provider.status();
        if status.phase == OcrPhase::Idle && status.indexed_items >= 1 {
            return true;
        }
        if status.phase == OcrPhase::Error {
            let error = status.last_error.unwrap_or_default();
            if error.contains("language pack") {
                eprintln!("SKIPPED recognition: {error}");
                return false;
            }
            panic!("external OCR worker failed unexpectedly: {error}");
        }
        assert!(
            Instant::now() < deadline,
            "external OCR worker did not finish recognition: {status:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_indexing_worker(provider: &Arc<dyn OcrStatusProvider>) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = provider.status();
        if status.phase == OcrPhase::Error {
            panic!("OCR failed before in-flight test: {:?}", status.last_error);
        }
        if status.phase == OcrPhase::Indexing {
            let pids = worker_pids();
            if let Some(pid) = pids.first().copied() {
                return pid;
            }
        }
        assert!(
            Instant::now() < deadline,
            "OCR did not enter an in-flight worker state: {status:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn wait_for_status(
    provider: &Arc<dyn OcrStatusProvider>,
    label: &str,
    predicate: impl Fn(&OcrStatus) -> bool,
) -> OcrStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = provider.status();
        if predicate(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "{label} was not observed: {status:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_single_worker(label: &str) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let pids = worker_pids();
        if pids.len() == 1 {
            return pids[0];
        }
        assert!(
            Instant::now() < deadline,
            "{label}: expected one child process, observed {pids:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_worker_count(expected: usize, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pids = worker_pids();
        if pids.len() == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{label}: expected {expected} child process, observed {pids:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn seed_batch(runtime: &AppRuntime, prefix: &str, count: usize, base_second: i64) {
    for index in 0..count {
        seed_evidence(
            runtime,
            &format!("{prefix}-{index:02}"),
            ENGLISH_FIXTURE,
            960,
            320,
            base_second + index as i64,
        );
    }
}

fn seed_evidence(
    runtime: &AppRuntime,
    id: &str,
    image_bytes: &[u8],
    width: u32,
    height: u32,
    offset_seconds: i64,
) {
    let blob_id = format!("blob-{id}");
    runtime
        .blobs()
        .put(&blob_id, image_bytes)
        .expect("store synthetic masked image");
    let captured_at = chrono::Utc::now() + chrono::Duration::seconds(offset_seconds);
    let evidence = VisualEvidence {
        id: id.to_owned(),
        device_id: "synthetic-device".to_owned(),
        display_id: "synthetic-display".to_owned(),
        captured_at,
        recorded_at: captured_at,
        blob_id,
        content_hash: format!("sha256:{id}"),
        width,
        height,
        mime_type: "image/png".to_owned(),
        duplicate_of: None,
        ocr_text: None,
        related_observation_ids: Vec::new(),
    };
    assert!(runtime
        .store()
        .insert_captured_visual_evidence(&evidence)
        .expect("store eligible masked evidence"));
}

fn worker_pids() -> Vec<u32> {
    let current = std::process::id();
    let mut pids = snapshot_processes()
        .into_iter()
        .filter(|(pid, parent, name)| {
            *parent == current && *pid > 0 && name.eq_ignore_ascii_case("thendock.exe")
        })
        .map(|(pid, _, _)| pid)
        .collect::<Vec<_>>();
    pids.sort_unstable();
    pids.dedup();
    pids
}

fn snapshot_processes() -> Vec<(u32, u32, String)> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    assert!(
        snapshot != INVALID_HANDLE_VALUE && !snapshot.is_null(),
        "create process snapshot"
    );
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut processes = Vec::new();
    let mut present = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while present {
        let end = entry
            .szExeFile
            .iter()
            .position(|value| *value == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        processes.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
        present = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe {
        CloseHandle(snapshot);
    }
    processes
}

fn process_thread_count() -> usize {
    let current = std::process::id();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    assert!(
        snapshot != INVALID_HANDLE_VALUE && !snapshot.is_null(),
        "create process thread snapshot"
    );
    let mut entry: THREADENTRY32 = unsafe { zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut count = 0_usize;
    let mut present = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while present {
        if entry.th32OwnerProcessID == current {
            count += 1;
        }
        present = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe {
        CloseHandle(snapshot);
    }
    count
}

fn process_handle_count() -> u32 {
    let mut count = 0_u32;
    let result = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    assert_ne!(result, 0, "read current process handle count");
    count
}

fn suspend_process_threads(pid: u32) {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    assert!(
        snapshot != INVALID_HANDLE_VALUE && !snapshot.is_null(),
        "create thread snapshot"
    );
    let mut entry: THREADENTRY32 = unsafe { zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut suspended = 0_usize;
    let mut present = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while present {
        if entry.th32OwnerProcessID == pid {
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            assert!(!thread.is_null(), "open OCR worker thread");
            let result = unsafe { SuspendThread(thread) };
            unsafe {
                CloseHandle(thread);
            }
            assert_ne!(result, u32::MAX, "suspend OCR worker thread");
            suspended += 1;
        }
        present = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe {
        CloseHandle(snapshot);
    }
    assert!(suspended > 0, "OCR worker had no threads to suspend");
}

fn terminate_process(pid: u32) {
    let process = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(
        !process.is_null(),
        "open OCR worker process for termination"
    );
    let terminated = unsafe { TerminateProcess(process, 137) };
    assert_ne!(terminated, 0, "terminate OCR worker process");
    let waited = unsafe { WaitForSingleObject(process, 5_000) };
    unsafe {
        CloseHandle(process);
    }
    assert_eq!(waited, WAIT_OBJECT_0, "reap terminated OCR worker process");
}

fn verify_parent_crash_reaps_worker(temp: &TempDir) {
    let root = temp.path().join("parent-crash");
    let data_dir = root.join("data");
    let pid_file = root.join("worker.pid");
    std::fs::create_dir_all(&root).expect("create parent crash helper directory");
    let helper = Command::new(std::env::current_exe().expect("current OCR test binary"))
        .args([
            "--ignored",
            "--exact",
            "ocr_worker_parent_crash_helper",
            "--nocapture",
        ])
        .env(HELPER_DATA_ENV, &data_dir)
        .env(HELPER_PID_FILE_ENV, &pid_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .expect("spawn OCR parent crash helper");
    let mut guard = ChildGuard {
        child: Some(helper),
    };
    let helper_pid = guard
        .child
        .as_ref()
        .map(Child::id)
        .expect("parent crash helper child");

    let deadline = Instant::now() + Duration::from_secs(15);
    let worker_pid = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                break pid;
            }
        }
        assert!(
            Instant::now() < deadline,
            "parent crash helper did not publish its OCR worker pid"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        process_exists(worker_pid),
        "helper OCR worker is not running"
    );

    terminate_process(helper_pid);
    if let Some(mut helper) = guard.child.take() {
        let _ = helper.wait();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_exists(worker_pid) {
        assert!(
            Instant::now() < deadline,
            "OCR worker {worker_pid} survived abrupt parent process death"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn process_exists(pid: u32) -> bool {
    snapshot_processes()
        .into_iter()
        .any(|(candidate, _, _)| candidate == pid)
}

struct ChildGuard {
    child: Option<Child>,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
#[ignore]
fn ocr_worker_parent_crash_helper() {
    let Some(data_dir) = std::env::var_os(HELPER_DATA_ENV) else {
        return;
    };
    let pid_file = std::env::var_os(HELPER_PID_FILE_ENV)
        .expect("OCR parent crash helper pid file environment");
    let config = AppConfig::isolated(std::path::PathBuf::from(data_dir))
        .with_passphrase("synthetic-parent-crash-ocr-passphrase", true)
        .with_ocr_worker_executable(env!("CARGO_BIN_EXE_thendock"));
    let runtime = AppRuntime::open(config).expect("open parent crash helper runtime");
    let provider = runtime.ocr();
    provider
        .control(OcrAction::Enable)
        .expect("enable parent crash helper OCR");
    let deadline = Instant::now() + Duration::from_secs(10);
    let worker_pid = loop {
        if let Some(pid) = worker_pids().first().copied() {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "parent crash helper did not start an OCR worker"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    std::thread::sleep(Duration::from_millis(100));
    std::fs::write(&pid_file, worker_pid.to_string()).expect("publish OCR worker pid");
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}
