use std::ffi::c_void;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use thendock_core::{CoreError, CoreResult};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{OcrCancellation, ProductionOcrEngine, OCR_RUNTIME_PREWARM_FLAG, OCR_WORKER_FLAG};

const FRAME_MAGIC: u32 = 0x3152_434F;
const FRAME_HEADER_BYTES: usize = 9;
const FRAME_READY: u8 = 0;
const FRAME_REQUEST: u8 = 1;
const FRAME_RESPONSE_OK: u8 = 2;
const FRAME_RESPONSE_INVALID_INPUT: u8 = 3;
const FRAME_RESPONSE_UNAVAILABLE: u8 = 4;
const MAX_EVIDENCE_ID_BYTES: usize = 1024;
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_REQUEST_PAYLOAD_BYTES: usize = 4 + MAX_EVIDENCE_ID_BYTES + MAX_IMAGE_BYTES;
const MAX_RESPONSE_PAYLOAD_BYTES: usize = 1024 * 1024;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(super) struct OutOfProcessOcrEngine {
    executable: Option<std::path::PathBuf>,
    request_timeout: Duration,
    state: Mutex<Option<WorkerProcess>>,
}

impl OutOfProcessOcrEngine {
    pub(super) fn new(executable: Option<std::path::PathBuf>, request_timeout: Duration) -> Self {
        Self {
            executable,
            request_timeout,
            state: Mutex::new(None),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Option<WorkerProcess>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn spawn_worker(&self, cancellation: &OcrCancellation) -> CoreResult<WorkerProcess> {
        let executable = self
            .executable
            .as_deref()
            .ok_or_else(|| unavailable("ocr_worker_executable_unavailable"))?;
        let mut worker = WorkerProcess::spawn(executable)?;
        if let Err(error) = worker.wait_ready(STARTUP_TIMEOUT, cancellation) {
            worker.stop();
            return Err(error);
        }
        Ok(worker)
    }

    fn unload_state(state: &mut Option<WorkerProcess>) {
        if let Some(mut worker) = state.take() {
            worker.stop();
        }
    }
}

impl ProductionOcrEngine for OutOfProcessOcrEngine {
    fn prepare(&self, cancellation: &OcrCancellation) -> CoreResult<()> {
        if cancellation.is_cancelled() {
            return Err(unavailable("ocr_cancelled"));
        }
        let mut state = self.state();
        if let Some(worker) = state.as_ref() {
            if worker.failed.load(Ordering::SeqCst) {
                Self::unload_state(&mut state);
                return Err(unavailable("ocr_worker_unavailable"));
            }
            return Ok(());
        }
        *state = Some(self.spawn_worker(cancellation)?);
        Ok(())
    }

    fn recognize(
        &self,
        evidence_id: &str,
        image_bytes: Vec<u8>,
        cancellation: &OcrCancellation,
    ) -> CoreResult<String> {
        if cancellation.is_cancelled() {
            return Err(unavailable("ocr_cancelled"));
        }
        let request = WorkerRequest::new(evidence_id, image_bytes)?;
        let mut state = self.state();
        if state
            .as_ref()
            .is_some_and(|worker| worker.failed.load(Ordering::SeqCst))
        {
            Self::unload_state(&mut state);
            return Err(unavailable("ocr_worker_unavailable"));
        }
        if state.is_none() {
            *state = Some(self.spawn_worker(cancellation)?);
        }
        let worker = state.as_ref().expect("worker was prepared above");
        let send_failed = match worker.requests.as_ref() {
            Some(sender) => sender.send(request).is_err(),
            None => true,
        };
        if send_failed {
            Self::unload_state(&mut state);
            return Err(unavailable("ocr_worker_disconnected"));
        }
        let outcome = wait_for_worker_reply(&worker.responses, self.request_timeout, cancellation);
        match outcome {
            ReplyWait::Reply(reply) if !reply.transport_failed => reply.result,
            ReplyWait::Reply(reply) => {
                Self::unload_state(&mut state);
                reply.result
            }
            ReplyWait::Cancelled => {
                Self::unload_state(&mut state);
                Err(unavailable("ocr_cancelled"))
            }
            ReplyWait::Timeout => {
                Self::unload_state(&mut state);
                Err(unavailable("ocr_worker_timeout"))
            }
            ReplyWait::Disconnected => {
                Self::unload_state(&mut state);
                Err(unavailable("ocr_worker_disconnected"))
            }
        }
    }

    fn unload(&self) {
        let mut state = self.state();
        Self::unload_state(&mut state);
    }
}

impl Drop for OutOfProcessOcrEngine {
    fn drop(&mut self) {
        self.unload();
    }
}

struct WorkerRequest {
    evidence_id: String,
    image_bytes: Vec<u8>,
}

impl WorkerRequest {
    fn new(evidence_id: &str, image_bytes: Vec<u8>) -> CoreResult<Self> {
        if evidence_id.is_empty() || evidence_id.len() > MAX_EVIDENCE_ID_BYTES {
            return Err(CoreError::InvalidInput(
                "ocr_evidence_id_invalid".to_owned(),
            ));
        }
        if image_bytes.is_empty() {
            return Err(CoreError::InvalidInput("ocr_image_empty".to_owned()));
        }
        if image_bytes.len() > MAX_IMAGE_BYTES {
            return Err(CoreError::InvalidInput(
                "ocr_image_payload_too_large".to_owned(),
            ));
        }
        Ok(Self {
            evidence_id: evidence_id.to_owned(),
            image_bytes,
        })
    }
}

struct WorkerReply {
    result: CoreResult<String>,
    transport_failed: bool,
}

enum ReplyWait {
    Reply(WorkerReply),
    Cancelled,
    Timeout,
    Disconnected,
}

fn wait_for_worker_reply(
    responses: &Receiver<WorkerReply>,
    request_timeout: Duration,
    cancellation: &OcrCancellation,
) -> ReplyWait {
    let deadline = Instant::now() + request_timeout;
    loop {
        if cancellation.is_cancelled() {
            return ReplyWait::Cancelled;
        }
        let now = Instant::now();
        if now >= deadline {
            return ReplyWait::Timeout;
        }
        let wait = deadline.saturating_duration_since(now).min(POLL_INTERVAL);
        match responses.recv_timeout(wait) {
            Ok(reply) => return ReplyWait::Reply(reply),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return ReplyWait::Disconnected,
        }
    }
}

struct WorkerProcess {
    child: Child,
    job: Option<KillOnCloseJob>,
    requests: Option<Sender<WorkerRequest>>,
    responses: Receiver<WorkerReply>,
    ready: Option<Receiver<CoreResult<()>>>,
    writer: Option<JoinHandle<()>>,
    reader: Option<JoinHandle<()>>,
    failed: Arc<AtomicBool>,
    stopped: bool,
}

impl WorkerProcess {
    fn spawn(executable: &Path) -> CoreResult<Self> {
        let mut command = Command::new(executable);
        configure_worker_command(&mut command);
        let mut child = command
            .spawn()
            .map_err(|_| unavailable("ocr_worker_spawn_failed"))?;
        let job = match KillOnCloseJob::assign(&child) {
            Ok(job) => job,
            Err(error) => {
                terminate_child(&mut child, None);
                return Err(error);
            }
        };
        let Some(stdin) = child.stdin.take() else {
            terminate_child(&mut child, Some(&job));
            return Err(unavailable("ocr_worker_stdio_unavailable"));
        };
        let Some(stdout) = child.stdout.take() else {
            terminate_child(&mut child, Some(&job));
            return Err(unavailable("ocr_worker_stdio_unavailable"));
        };
        let (requests_tx, requests_rx) = mpsc::channel::<WorkerRequest>();
        let (responses_tx, responses_rx) = mpsc::channel::<WorkerReply>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<CoreResult<()>>(1);
        let failed = Arc::new(AtomicBool::new(false));

        let writer_responses = responses_tx.clone();
        let writer_failed = failed.clone();
        let writer = match thread::Builder::new()
            .name("thendock-ocr-ipc-write".to_owned())
            .spawn(move || writer_loop(stdin, requests_rx, writer_responses, writer_failed))
        {
            Ok(handle) => handle,
            Err(_) => {
                drop(requests_tx);
                terminate_child(&mut child, Some(&job));
                return Err(unavailable("ocr_worker_writer_start_failed"));
            }
        };

        let reader_failed = failed.clone();
        let reader = match thread::Builder::new()
            .name("thendock-ocr-ipc-read".to_owned())
            .spawn(move || reader_loop(stdout, ready_tx, responses_tx, reader_failed))
        {
            Ok(handle) => handle,
            Err(_) => {
                drop(requests_tx);
                terminate_child(&mut child, Some(&job));
                let _ = writer.join();
                return Err(unavailable("ocr_worker_reader_start_failed"));
            }
        };

        Ok(Self {
            child,
            job: Some(job),
            requests: Some(requests_tx),
            responses: responses_rx,
            ready: Some(ready_rx),
            writer: Some(writer),
            reader: Some(reader),
            failed,
            stopped: false,
        })
    }

    fn wait_ready(
        &mut self,
        startup_timeout: Duration,
        cancellation: &OcrCancellation,
    ) -> CoreResult<()> {
        let ready = self
            .ready
            .take()
            .ok_or_else(|| unavailable("ocr_worker_startup_state_invalid"))?;
        let deadline = Instant::now() + startup_timeout;
        loop {
            if cancellation.is_cancelled() {
                return Err(unavailable("ocr_cancelled"));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(unavailable("ocr_worker_startup_timeout"));
            }
            let wait = deadline.saturating_duration_since(now).min(POLL_INTERVAL);
            match ready.recv_timeout(wait) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(unavailable("ocr_worker_startup_disconnected"));
                }
            }
        }
    }

    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.failed.store(true, Ordering::SeqCst);
        self.requests.take();
        terminate_child(&mut self.child, self.job.as_ref());
        self.job.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn configure_worker_command(command: &mut Command) {
    configure_child_command(command, OCR_WORKER_FLAG);
}

fn configure_child_command(command: &mut Command, internal_argument: &str) {
    command
        .arg(internal_argument)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    for key in ["SystemRoot", "WINDIR", "PATH"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    if let Some(value) = std::env::var_os("THENDOCK_OCR_LANGUAGE") {
        command.env("THENDOCK_OCR_LANGUAGE", value);
    }
}

/// Initializes Windows' one-time process/pipe handle caches before UI module
/// baselines are taken. The probe child exits immediately and receives no data.
pub(super) fn prewarm_worker_runtime() {
    static PREWARM: Once = Once::new();
    PREWARM.call_once(|| {
        let Ok(executable) = std::env::current_exe() else {
            return;
        };
        let mut command = Command::new(executable);
        configure_child_command(&mut command, OCR_RUNTIME_PREWARM_FLAG);
        if let Ok(mut child) = command.spawn() {
            drop(child.stdin.take());
            drop(child.stdout.take());
            let _ = child.wait();
        }
    });
}

fn terminate_child(child: &mut Child, job: Option<&KillOnCloseJob>) {
    if let Some(job) = job {
        job.terminate();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn writer_loop(
    mut stdin: ChildStdin,
    requests: Receiver<WorkerRequest>,
    responses: Sender<WorkerReply>,
    failed: Arc<AtomicBool>,
) {
    while let Ok(request) = requests.recv() {
        let result = write_request_frame(&mut stdin, &request).and_then(|()| stdin.flush());
        if result.is_err() {
            failed.store(true, Ordering::SeqCst);
            let _ = responses.send(WorkerReply {
                result: Err(unavailable("ocr_worker_write_failed")),
                transport_failed: true,
            });
            break;
        }
    }
}

fn reader_loop(
    mut stdout: ChildStdout,
    ready: SyncSender<CoreResult<()>>,
    responses: Sender<WorkerReply>,
    failed: Arc<AtomicBool>,
) {
    let ready_result = match read_frame(&mut stdout, 0) {
        Ok(Some(frame)) if frame.kind == FRAME_READY && frame.payload.is_empty() => Ok(()),
        Ok(Some(_)) => Err(unavailable("ocr_worker_ready_invalid")),
        Ok(None) => Err(unavailable("ocr_worker_startup_eof")),
        Err(_) => Err(unavailable("ocr_worker_startup_read_failed")),
    };
    if ready_result.is_err() {
        failed.store(true, Ordering::SeqCst);
    }
    if ready.send(ready_result).is_err() || failed.load(Ordering::SeqCst) {
        return;
    }
    loop {
        match read_frame(&mut stdout, MAX_RESPONSE_PAYLOAD_BYTES) {
            Ok(Some(frame)) => match decode_response(frame) {
                Some(result) => {
                    if responses
                        .send(WorkerReply {
                            result,
                            transport_failed: false,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                None => {
                    failed.store(true, Ordering::SeqCst);
                    let _ = responses.send(WorkerReply {
                        result: Err(unavailable("ocr_worker_protocol_invalid")),
                        transport_failed: true,
                    });
                    break;
                }
            },
            Ok(None) => {
                failed.store(true, Ordering::SeqCst);
                let _ = responses.send(WorkerReply {
                    result: Err(unavailable("ocr_worker_eof")),
                    transport_failed: true,
                });
                break;
            }
            Err(_) => {
                failed.store(true, Ordering::SeqCst);
                let _ = responses.send(WorkerReply {
                    result: Err(unavailable("ocr_worker_read_failed")),
                    transport_failed: true,
                });
                break;
            }
        }
    }
}

struct Frame {
    kind: u8,
    payload: Vec<u8>,
}

#[cfg(test)]
fn encode_request(evidence_id: &str, image_bytes: &[u8]) -> CoreResult<Vec<u8>> {
    let request = WorkerRequest::new(evidence_id, image_bytes.to_vec())?;
    let id_length = u32::try_from(request.evidence_id.len())
        .map_err(|_| CoreError::InvalidInput("ocr_evidence_id_invalid".to_owned()))?;
    let mut payload = Vec::with_capacity(4 + request.evidence_id.len() + request.image_bytes.len());
    payload.extend_from_slice(&id_length.to_le_bytes());
    payload.extend_from_slice(request.evidence_id.as_bytes());
    payload.extend_from_slice(&request.image_bytes);
    Ok(payload)
}

fn decode_request(payload: &[u8]) -> CoreResult<(String, Vec<u8>)> {
    let Some(id_length_bytes) = payload.get(..4) else {
        return Err(CoreError::InvalidInput(
            "ocr_worker_request_invalid".to_owned(),
        ));
    };
    let id_length = u32::from_le_bytes(
        id_length_bytes
            .try_into()
            .map_err(|_| CoreError::InvalidInput("ocr_worker_request_invalid".to_owned()))?,
    ) as usize;
    if id_length == 0 || id_length > MAX_EVIDENCE_ID_BYTES {
        return Err(CoreError::InvalidInput(
            "ocr_evidence_id_invalid".to_owned(),
        ));
    }
    let id_end = 4_usize
        .checked_add(id_length)
        .ok_or_else(|| CoreError::InvalidInput("ocr_worker_request_invalid".to_owned()))?;
    let Some(evidence_id_bytes) = payload.get(4..id_end) else {
        return Err(CoreError::InvalidInput(
            "ocr_worker_request_invalid".to_owned(),
        ));
    };
    let evidence_id = std::str::from_utf8(evidence_id_bytes)
        .map_err(|_| CoreError::InvalidInput("ocr_evidence_id_invalid".to_owned()))?
        .to_owned();
    let image_bytes = payload.get(id_end..).unwrap_or_default().to_vec();
    WorkerRequest::new(&evidence_id, image_bytes)
        .map(|request| (request.evidence_id, request.image_bytes))
}

fn encode_response(result: &CoreResult<String>) -> (u8, Vec<u8>) {
    match result {
        Ok(text) => (FRAME_RESPONSE_OK, text.as_bytes().to_vec()),
        Err(CoreError::InvalidInput(message)) => {
            (FRAME_RESPONSE_INVALID_INPUT, message.as_bytes().to_vec())
        }
        Err(error) => (
            FRAME_RESPONSE_UNAVAILABLE,
            error.to_string().as_bytes().to_vec(),
        ),
    }
}

fn decode_response(frame: Frame) -> Option<CoreResult<String>> {
    let payload = String::from_utf8(frame.payload).ok()?;
    match frame.kind {
        FRAME_RESPONSE_OK => Some(Ok(payload)),
        FRAME_RESPONSE_INVALID_INPUT => Some(Err(CoreError::InvalidInput(payload))),
        FRAME_RESPONSE_UNAVAILABLE => Some(Err(CoreError::Unavailable(payload))),
        _ => None,
    }
}

fn write_frame<W: Write>(writer: &mut W, kind: u8, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload too large"))?;
    let mut header = [0_u8; FRAME_HEADER_BYTES];
    header[..4].copy_from_slice(&FRAME_MAGIC.to_le_bytes());
    header[4] = kind;
    header[5..].copy_from_slice(&length.to_le_bytes());
    writer.write_all(&header)?;
    writer.write_all(payload)
}

fn write_request_frame<W: Write>(writer: &mut W, request: &WorkerRequest) -> io::Result<()> {
    let id_length = u32::try_from(request.evidence_id.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "evidence id too long"))?;
    let payload_length = 4_usize
        .checked_add(request.evidence_id.len())
        .and_then(|length| length.checked_add(request.image_bytes.len()))
        .and_then(|length| u32::try_from(length).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "request too large"))?;
    let mut header = [0_u8; FRAME_HEADER_BYTES];
    header[..4].copy_from_slice(&FRAME_MAGIC.to_le_bytes());
    header[4] = FRAME_REQUEST;
    header[5..].copy_from_slice(&payload_length.to_le_bytes());
    writer.write_all(&header)?;
    writer.write_all(&id_length.to_le_bytes())?;
    writer.write_all(request.evidence_id.as_bytes())?;
    writer.write_all(&request.image_bytes)
}

fn read_frame<R: Read>(reader: &mut R, max_payload: usize) -> io::Result<Option<Frame>> {
    let mut first = [0_u8; 1];
    loop {
        match reader.read(&mut first) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let mut rest = [0_u8; FRAME_HEADER_BYTES - 1];
    reader.read_exact(&mut rest)?;
    let mut header = [0_u8; FRAME_HEADER_BYTES];
    header[0] = first[0];
    header[1..].copy_from_slice(&rest);
    let magic = u32::from_le_bytes(
        header[..4]
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid magic"))?,
    );
    if magic != FRAME_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid frame magic",
        ));
    }
    let kind = header[4];
    let length = u32::from_le_bytes(
        header[5..]
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid length"))?,
    ) as usize;
    if length > max_payload {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame payload exceeds limit",
        ));
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload)?;
    Ok(Some(Frame { kind, payload }))
}

struct KillOnCloseJob(usize);

impl KillOnCloseJob {
    fn assign(child: &Child) -> CoreResult<Self> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(unavailable("ocr_worker_job_creation_failed"));
        }
        let job = Self(handle as usize);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                job.handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            return Err(unavailable("ocr_worker_job_configuration_failed"));
        }
        let assigned =
            unsafe { AssignProcessToJobObject(job.handle(), child.as_raw_handle() as HANDLE) };
        if assigned == 0 {
            return Err(unavailable("ocr_worker_job_assignment_failed"));
        }
        Ok(job)
    }

    fn handle(&self) -> HANDLE {
        self.0 as HANDLE
    }

    fn terminate(&self) {
        unsafe {
            TerminateJobObject(self.handle(), 1);
        }
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle());
        }
    }
}

pub(super) fn run_worker_stdio() -> ExitCode {
    let engine = super::windows_ocr::WindowsLocalOcrEngine::new();
    let cancellation = OcrCancellation::detached();
    let mut stdin = BufReader::new(io::stdin().lock());
    let mut stdout = BufWriter::new(io::stdout().lock());
    if write_frame(&mut stdout, FRAME_READY, &[]).is_err() || stdout.flush().is_err() {
        return ExitCode::from(1);
    }
    loop {
        let frame = match read_frame(&mut stdin, MAX_REQUEST_PAYLOAD_BYTES) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(_) => return ExitCode::from(1),
        };
        let result = if frame.kind == FRAME_REQUEST {
            decode_request(&frame.payload).and_then(|(evidence_id, image_bytes)| {
                engine.recognize(&evidence_id, image_bytes, &cancellation)
            })
        } else {
            Err(unavailable("ocr_worker_protocol_invalid"))
        };
        let (kind, payload) = encode_response(&result);
        if write_frame(&mut stdout, kind, &payload).is_err() || stdout.flush().is_err() {
            return ExitCode::from(1);
        }
    }
    engine.unload();
    ExitCode::SUCCESS
}

fn unavailable(code: &str) -> CoreError {
    CoreError::Unavailable(code.to_owned())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn frame_protocol_round_trips_and_preserves_clean_eof() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, FRAME_RESPONSE_OK, b"recognized").expect("write frame");
        let mut cursor = Cursor::new(bytes);
        let frame = read_frame(&mut cursor, MAX_RESPONSE_PAYLOAD_BYTES)
            .expect("read frame")
            .expect("frame");
        assert_eq!(frame.kind, FRAME_RESPONSE_OK);
        assert_eq!(frame.payload, b"recognized");
        assert!(read_frame(&mut cursor, 16).expect("clean eof").is_none());
        assert!(read_frame(&mut Cursor::new(Vec::<u8>::new()), 16)
            .expect("empty eof")
            .is_none());
    }

    #[test]
    fn request_payload_contains_only_evidence_id_and_masked_image() {
        let payload = encode_request("evidence-id", b"masked-png").expect("encode request");
        let (evidence_id, image) = decode_request(&payload).expect("decode request");
        assert_eq!(evidence_id, "evidence-id");
        assert_eq!(image, b"masked-png");
        assert!(decode_request(&[0_u8; 3]).is_err());

        let too_large = vec![0_u8; MAX_IMAGE_BYTES + 1];
        assert!(matches!(
            WorkerRequest::new("evidence-id", too_large),
            Err(CoreError::InvalidInput(reason)) if reason == "ocr_image_payload_too_large"
        ));
    }

    #[test]
    fn worker_environment_is_minimal_and_excludes_application_secrets() {
        let mut command = Command::new("thendock.exe");
        configure_worker_command(&mut command);
        for (key, _) in command.get_envs() {
            let key = key.to_string_lossy();
            assert!(
                !matches!(
                    key.as_ref(),
                    "THENDOCK_PASSPHRASE"
                        | "THENDOCK_DATA_DIR"
                        | "THENDOCK_KEY_PROVIDER"
                        | "THENDOCK_TEST_FAST_KDF"
                        | "THENDOCK_UI_AGENT_ID"
                        | "THENDOCK_DEVICE_ID"
                ),
                "sensitive environment variable passed to OCR worker: {key}"
            );
            assert!(
                !key.starts_with("THENDOCK_") || key == "THENDOCK_OCR_LANGUAGE",
                "unexpected ThenDock environment variable passed to OCR worker: {key}"
            );
        }
    }

    #[test]
    fn waiting_for_a_worker_reply_times_out_and_observes_cancellation() {
        let (_sender, receiver) = mpsc::channel::<WorkerReply>();
        let timed_out = wait_for_worker_reply(
            &receiver,
            Duration::from_millis(120),
            &OcrCancellation::detached(),
        );
        assert!(matches!(timed_out, ReplyWait::Timeout));

        let cancellation = OcrCancellation::detached();
        let cancel_from_thread = cancellation.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            cancel_from_thread.cancel();
        });
        let started = Instant::now();
        let cancelled = wait_for_worker_reply(&receiver, Duration::from_secs(5), &cancellation);
        assert!(matches!(cancelled, ReplyWait::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(2));
        canceller.join().expect("cancellation thread");
    }

    #[test]
    fn closing_the_job_handle_terminates_the_assigned_process() {
        let mut command = Command::new("ping.exe");
        command
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let mut child = command.spawn().expect("spawn synthetic job process");
        let job = KillOnCloseJob::assign(&child).expect("assign process to job");
        assert!(
            child.try_wait().expect("check job process").is_none(),
            "synthetic process exited before job handle close"
        );
        drop(job);
        let started = Instant::now();
        child.wait().expect("wait for killed process");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
