use std::env;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thendock_privacy::SecretBytes;

#[derive(Clone, Debug)]
pub enum KeySource {
    Auto,
    Dpapi,
    Passphrase {
        passphrase: SecretBytes,
        fast_kdf: bool,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum OcrWorkerMode {
    IsolatedInProcess,
    ExternalWorker {
        executable: Option<PathBuf>,
        request_timeout: Duration,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AiProviderConfig {
    #[default]
    Disabled,
    Command {
        program: PathBuf,
        args: Vec<String>,
    },
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub data_dir: PathBuf,
    pub device_id: String,
    pub ui_bind: SocketAddr,
    pub ui_agent_id: String,
    pub key_source: KeySource,
    pub capture_tick_interval_secs: u64,
    pub retention_purge_interval_secs: u64,
    pub agent_sync_interval_secs: u64,
    pub ai_provider: AiProviderConfig,
    pub isolated: bool,
    pub(crate) ocr_worker_mode: OcrWorkerMode,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, String> {
        let data_dir = match env::var_os("THENDOCK_DATA_DIR") {
            Some(value) if !value.is_empty() => PathBuf::from(value),
            Some(_) => return Err("THENDOCK_DATA_DIR must not be empty".to_owned()),
            None => default_data_dir()?,
        };
        let ui_bind_text =
            env::var("THENDOCK_UI_BIND").unwrap_or_else(|_| "127.0.0.1:0".to_owned());
        let ui_bind = ui_bind_text
            .parse::<SocketAddr>()
            .map_err(|error| format!("invalid THENDOCK_UI_BIND `{ui_bind_text}`: {error}"))?;
        let ui_agent_id =
            env::var("THENDOCK_UI_AGENT_ID").unwrap_or_else(|_| "local-user".to_owned());
        if ui_agent_id.trim().is_empty() {
            return Err("THENDOCK_UI_AGENT_ID must not be empty".to_owned());
        }
        let device_id =
            env::var("THENDOCK_DEVICE_ID").unwrap_or_else(|_| "local-device".to_owned());
        if device_id.trim().is_empty() {
            return Err("THENDOCK_DEVICE_ID must not be empty".to_owned());
        }
        let passphrase = env::var("THENDOCK_PASSPHRASE").ok();
        let provider = env::var("THENDOCK_KEY_PROVIDER")
            .unwrap_or_else(|_| "auto".to_owned())
            .to_ascii_lowercase();
        let fast_kdf = env::var("THENDOCK_TEST_FAST_KDF").is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "fast"
            )
        });
        let key_source = match provider.as_str() {
            "auto" if passphrase.is_some() => KeySource::Passphrase {
                passphrase: require_passphrase(passphrase)?,
                fast_kdf,
            },
            "auto" => KeySource::Dpapi,
            "dpapi" => {
                if passphrase.is_some() {
                    return Err(
                        "THENDOCK_KEY_PROVIDER=dpapi conflicts with THENDOCK_PASSPHRASE".to_owned(),
                    );
                }
                KeySource::Dpapi
            }
            "passphrase" => KeySource::Passphrase {
                passphrase: require_passphrase(passphrase)?,
                fast_kdf,
            },
            other => {
                return Err(format!(
                    "unsupported THENDOCK_KEY_PROVIDER `{other}`; use auto, dpapi or passphrase"
                ))
            }
        };
        let capture_tick_interval_secs =
            parse_interval("THENDOCK_CAPTURE_TICK_INTERVAL_SECS", 5, 1..=60)?;
        let retention_purge_interval_secs =
            parse_interval("THENDOCK_RETENTION_PURGE_INTERVAL_SECS", 3600, 60..=86_400)?;
        let agent_sync_interval_secs =
            parse_interval("THENDOCK_AGENT_SYNC_INTERVAL_SECS", 300, 30..=3600)?;
        let ai_provider = parse_ai_provider_from_env()?;
        Ok(Self {
            data_dir,
            device_id,
            ui_bind,
            ui_agent_id,
            key_source,
            capture_tick_interval_secs,
            retention_purge_interval_secs,
            agent_sync_interval_secs,
            ai_provider,
            isolated: false,
            ocr_worker_mode: OcrWorkerMode::ExternalWorker {
                executable: None,
                request_timeout: crate::ocr::DEFAULT_OCR_WORKER_TIMEOUT,
            },
        })
    }

    pub fn isolated(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            device_id: "synthetic-device".to_owned(),
            ui_bind: "127.0.0.1:0"
                .parse()
                .expect("static loopback address is valid"),
            ui_agent_id: "local-user".to_owned(),
            key_source: KeySource::Auto,
            capture_tick_interval_secs: 5,
            retention_purge_interval_secs: 3600,
            agent_sync_interval_secs: 300,
            ai_provider: AiProviderConfig::Disabled,
            isolated: true,
            ocr_worker_mode: OcrWorkerMode::IsolatedInProcess,
        }
    }

    pub fn with_ai_command(mut self, program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        self.ai_provider = AiProviderConfig::Command {
            program: program.into(),
            args,
        };
        self
    }

    pub fn with_agent_sync_interval_secs(mut self, seconds: u64) -> Self {
        self.agent_sync_interval_secs = seconds.clamp(30, 3600);
        self
    }

    pub fn with_passphrase(mut self, passphrase: impl AsRef<str>, fast_kdf: bool) -> Self {
        self.key_source = KeySource::Passphrase {
            passphrase: SecretBytes::new(passphrase.as_ref().as_bytes().to_vec()),
            fast_kdf,
        };
        self
    }

    /// Uses a separate OCR worker executable. Production entry points already
    /// use the same executable in hidden worker mode; this is also available
    /// to integration harnesses running outside that executable.
    pub fn with_ocr_worker_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.ocr_worker_mode = OcrWorkerMode::ExternalWorker {
            executable: Some(executable.into()),
            request_timeout: self.ocr_worker_request_timeout(),
        };
        self
    }

    /// Bounds one OCR worker request before the worker is terminated and
    /// reaped. Production uses a fixed budget and does not read environment
    /// variables for this value.
    pub fn with_ocr_worker_timeout(mut self, request_timeout: Duration) -> Self {
        let executable = match &self.ocr_worker_mode {
            OcrWorkerMode::ExternalWorker { executable, .. } => executable.clone(),
            OcrWorkerMode::IsolatedInProcess => None,
        };
        self.ocr_worker_mode = OcrWorkerMode::ExternalWorker {
            executable,
            request_timeout: request_timeout.max(Duration::from_millis(50)),
        };
        self
    }

    pub(crate) fn ocr_worker_mode(&self) -> &OcrWorkerMode {
        &self.ocr_worker_mode
    }

    fn ocr_worker_request_timeout(&self) -> Duration {
        match &self.ocr_worker_mode {
            OcrWorkerMode::ExternalWorker {
                request_timeout, ..
            } => *request_timeout,
            OcrWorkerMode::IsolatedInProcess => crate::ocr::DEFAULT_OCR_WORKER_TIMEOUT,
        }
    }

    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("context.sqlite3")
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.data_dir.join("blobs")
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.data_dir.join("temp")
    }

    pub fn keys_dir(&self) -> PathBuf {
        self.data_dir.join("keys")
    }

    pub fn grants_dir(&self) -> PathBuf {
        self.data_dir.join("grants")
    }

    pub fn policy_dir(&self) -> PathBuf {
        self.data_dir.join("policy")
    }

    pub fn preferences_dir(&self) -> PathBuf {
        self.data_dir.join("preferences")
    }

    pub fn markers_dir(&self) -> PathBuf {
        self.data_dir.join("activity")
    }

    pub fn audit_path(&self) -> PathBuf {
        self.data_dir.join("audit.jsonl")
    }
}

pub fn ensure_directory(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|error| format!("failed to create {}: {error}", path.display()))
}

fn require_passphrase(passphrase: Option<String>) -> Result<SecretBytes, String> {
    let passphrase = passphrase.unwrap_or_default();
    if passphrase.len() < 8 {
        return Err("THENDOCK_PASSPHRASE must contain at least 8 characters".to_owned());
    }
    Ok(SecretBytes::new(passphrase.into_bytes()))
}

fn parse_interval(
    name: &str,
    default: u64,
    allowed: std::ops::RangeInclusive<u64>,
) -> Result<u64, String> {
    let Some(raw) = env::var(name).ok() else {
        return Ok(default);
    };
    let value = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("{name} must be an integer number of seconds"))?;
    if !allowed.contains(&value) {
        return Err(format!(
            "{name} must be within {}..={} seconds",
            allowed.start(),
            allowed.end()
        ));
    }
    Ok(value)
}

fn parse_ai_provider_from_env() -> Result<AiProviderConfig, String> {
    let enabled = env::var("THENDOCK_AI_ENABLED")
        .ok()
        .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"));
    if !enabled {
        return Ok(AiProviderConfig::Disabled);
    }
    let command = env::var("THENDOCK_AI_COMMAND")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "THENDOCK_AI_ENABLED requires a non-empty THENDOCK_AI_COMMAND".to_owned())?;
    if command.chars().any(char::is_control) {
        return Err("THENDOCK_AI_COMMAND must not contain control characters".to_owned());
    }
    let args = match env::var("THENDOCK_AI_ARGS_JSON") {
        Ok(raw) if !raw.trim().is_empty() => {
            let parsed: Vec<String> = serde_json::from_str(&raw)
                .map_err(|_| "THENDOCK_AI_ARGS_JSON must be a JSON string array".to_owned())?;
            if parsed.iter().any(|arg| arg.chars().any(char::is_control)) {
                return Err(
                    "THENDOCK_AI_ARGS_JSON entries must not contain control characters".to_owned(),
                );
            }
            parsed
        }
        _ => Vec::new(),
    };
    Ok(AiProviderConfig::Command {
        program: PathBuf::from(command),
        args,
    })
}

fn default_data_dir() -> Result<PathBuf, String> {
    if cfg!(windows) {
        if let Some(local) = env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
            return Ok(PathBuf::from(local).join("ThenDock"));
        }
    }
    if let Some(data) = env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(data).join("thendock"));
    }
    if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(home).join(".local/share/thendock"));
    }
    Err("cannot determine data directory; set THENDOCK_DATA_DIR".to_owned())
}
