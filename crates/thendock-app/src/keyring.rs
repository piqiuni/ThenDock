use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context as _, Result};
use thendock_privacy::{
    KeyProvider, PassphraseConfig, PassphraseKeyProvider, ProtectedKeyProvider, SecretBytes,
};

use crate::config::KeySource;

pub struct LoadedKey {
    pub provider: Arc<dyn KeyProvider>,
    pub kind: &'static str,
    pub path: PathBuf,
}

pub fn load_or_create_key(
    database_path: &Path,
    keys_dir: &Path,
    source: &KeySource,
) -> Result<LoadedKey> {
    let dpapi_path = keys_dir.join("master.dpapi");
    let passphrase_path = keys_dir.join("master.tdk");
    if dpapi_path.exists() && passphrase_path.exists() {
        bail!(
            "ambiguous key material in {}: both master.dpapi and master.tdk exist",
            keys_dir.display()
        );
    }
    let database_exists = fs::metadata(database_path)
        .map(|metadata| metadata.len() > 0)
        .unwrap_or(false);
    if database_exists && !dpapi_path.exists() && !passphrase_path.exists() {
        bail!(
            "encrypted store {} exists but key material is missing; refusing to create a new key",
            database_path.display()
        );
    }
    fs::create_dir_all(keys_dir)
        .with_context(|| format!("failed to create key directory {}", keys_dir.display()))?;

    match source {
        KeySource::Passphrase {
            passphrase,
            fast_kdf,
        } => {
            if dpapi_path.exists() {
                bail!("existing key uses DPAPI but THENDOCK_PASSPHRASE selected passphrase mode");
            }
            load_or_create_passphrase(&passphrase_path, passphrase, *fast_kdf)
        }
        KeySource::Auto | KeySource::Dpapi => {
            if passphrase_path.exists() {
                bail!(
                    "existing key uses a passphrase; set THENDOCK_PASSPHRASE or choose passphrase mode"
                );
            }
            load_or_create_dpapi(&dpapi_path)
        }
    }
}

fn load_or_create_passphrase(
    path: &Path,
    passphrase: &SecretBytes,
    fast_kdf: bool,
) -> Result<LoadedKey> {
    let passphrase_text = std::str::from_utf8(passphrase.as_slice())
        .context("THENDOCK_PASSPHRASE must be valid UTF-8")?;
    let provider = if path.exists() {
        PassphraseKeyProvider::load_from_file(path)
            .with_context(|| format!("failed to load key file {}", path.display()))?
    } else {
        let config = if fast_kdf {
            PassphraseConfig::fast_for_tests()
        } else {
            PassphraseConfig::default()
        };
        let provider = PassphraseKeyProvider::create_with_config(passphrase_text, config)
            .context("failed to create passphrase-protected master key")?;
        provider
            .save_wrapped(path)
            .with_context(|| format!("failed to save key file {}", path.display()))?;
        provider
    };
    provider
        .unlock(passphrase_text)
        .context("failed to unlock encrypted store: invalid passphrase or corrupt key")?;
    if !provider.is_unlocked() {
        bail!("key provider reported locked after unlock");
    }
    Ok(LoadedKey {
        provider: Arc::new(provider),
        kind: "passphrase-argon2id",
        path: path.to_path_buf(),
    })
}

#[cfg(windows)]
fn load_or_create_dpapi(path: &Path) -> Result<LoadedKey> {
    use thendock_privacy::{DpapiKeyProtector, KeyProtector};

    let protector: Arc<dyn KeyProtector> = Arc::new(DpapiKeyProtector::new());
    let provider = if path.exists() {
        let protected = fs::read(path)
            .with_context(|| format!("failed to read key file {}", path.display()))?;
        ProtectedKeyProvider::from_protected(protector, protected)
    } else {
        let provider = ProtectedKeyProvider::create(protector)
            .context("failed to create DPAPI-protected master key")?;
        write_atomic(path, provider.protected_key_bytes())
            .with_context(|| format!("failed to save key file {}", path.display()))?;
        provider
    };
    provider
        .unlock()
        .context("failed to unlock encrypted store with Windows DPAPI")?;
    if !provider.is_unlocked() {
        bail!("key provider reported locked after unlock");
    }
    Ok(LoadedKey {
        provider: Arc::new(provider),
        kind: "windows-dpapi",
        path: path.to_path_buf(),
    })
}

#[cfg(not(windows))]
fn load_or_create_dpapi(_path: &Path) -> Result<LoadedKey> {
    bail!(
        "Windows DPAPI is unavailable on this platform; set THENDOCK_PASSPHRASE and \
         THENDOCK_KEY_PROVIDER=passphrase"
    )
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("key path has no parent directory")?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".key-{}-tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
