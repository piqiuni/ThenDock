use std::fmt;
use std::sync::{Arc, RwLock};

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hmac::{Hmac, Mac};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use thendock_core::{CoreError, CoreResult};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::presence::{require_presence, UserPresenceVerifier};

pub const MASTER_KEY_LEN: usize = 32;
const FIELD_MAGIC: &[u8; 4] = b"TDF1";
const KEY_MAGIC: &[u8; 4] = b"TDK1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const FIELD_OVERHEAD: usize = 4 + NONCE_LEN + TAG_LEN;
const KEY_HEADER_LEN: usize = 4 + 4 + 4 + 4 + SALT_LEN;
const MIN_PASSPHRASE_LEN: usize = 8;

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct MasterKey([u8; MASTER_KEY_LEN]);

impl MasterKey {
    pub fn generate() -> CoreResult<Self> {
        let mut bytes = [0_u8; MASTER_KEY_LEN];
        getrandom::getrandom(&mut bytes)
            .map_err(|_| CoreError::Unavailable("random_source_unavailable".into()))?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; MASTER_KEY_LEN]) -> Self {
        Self(bytes)
    }

    pub fn to_secret_bytes(&self) -> SecretBytes {
        SecretBytes::new(self.0.to_vec())
    }

    pub(crate) fn as_bytes(&self) -> &[u8; MASTER_KEY_LEN] {
        &self.0
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MasterKey([REDACTED])")
    }
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SecretBytes([REDACTED; {} bytes])", self.0.len())
    }
}

#[derive(Clone)]
pub struct FieldCipher {
    key: MasterKey,
}

impl fmt::Debug for FieldCipher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FieldCipher([REDACTED])")
    }
}

impl FieldCipher {
    pub fn new(key: &MasterKey) -> Self {
        Self { key: key.clone() }
    }

    pub fn encrypt(&self, plaintext: &[u8], aad: &[u8]) -> CoreResult<Vec<u8>> {
        let mut nonce = [0_u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce)
            .map_err(|_| CoreError::Unavailable("random_source_unavailable".into()))?;
        let cipher = XChaCha20Poly1305::new_from_slice(self.key.as_bytes())
            .map_err(|_| CoreError::Unavailable("cipher_unavailable".into()))?;
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| CoreError::Unavailable("encryption_failed".into()))?;

        let mut envelope = Vec::with_capacity(FIELD_OVERHEAD + plaintext.len());
        envelope.extend_from_slice(FIELD_MAGIC);
        envelope.extend_from_slice(&nonce);
        envelope.extend_from_slice(&ciphertext);
        Ok(envelope)
    }

    pub fn keyed_digest(&self, domain: &[u8], input: &[u8]) -> CoreResult<[u8; 32]> {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(self.key.as_bytes())
            .map_err(|_| CoreError::Unavailable("keyed_digest_unavailable".into()))?;
        mac.update(&(domain.len() as u64).to_le_bytes());
        mac.update(domain);
        mac.update(input);
        let bytes = mac.finalize().into_bytes();
        let mut digest = [0_u8; 32];
        digest.copy_from_slice(&bytes);
        Ok(digest)
    }

    pub fn decrypt(&self, envelope: &[u8], aad: &[u8]) -> CoreResult<SecretBytes> {
        if envelope.len() < FIELD_OVERHEAD || &envelope[..4] != FIELD_MAGIC {
            return Err(CoreError::InvalidInput("invalid_encrypted_envelope".into()));
        }
        let nonce = XNonce::from_slice(&envelope[4..4 + NONCE_LEN]);
        let cipher = XChaCha20Poly1305::new_from_slice(self.key.as_bytes())
            .map_err(|_| CoreError::Unavailable("cipher_unavailable".into()))?;
        let plaintext = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &envelope[4 + NONCE_LEN..],
                    aad,
                },
            )
            .map_err(|_| CoreError::PermissionDenied("authenticated_decryption_failed".into()))?;
        Ok(SecretBytes::new(plaintext))
    }

    pub fn encrypt_json<T: Serialize>(&self, value: &T, aad: &[u8]) -> CoreResult<Vec<u8>> {
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(value)?);
        self.encrypt(&plaintext, aad)
    }

    pub fn decrypt_json<T: DeserializeOwned>(&self, envelope: &[u8], aad: &[u8]) -> CoreResult<T> {
        let plaintext = self.decrypt(envelope, aad)?;
        serde_json::from_slice(plaintext.as_slice()).map_err(CoreError::from)
    }
}

/// Key material source shared by encrypted stores.
pub trait KeyProvider: Send + Sync {
    fn is_unlocked(&self) -> bool;
    fn current_key(&self) -> CoreResult<MasterKey>;
    fn lock(&self);
}

/// OS or user-presence backed protection for key bytes at rest.
pub trait KeyProtector: Send + Sync {
    fn protect(&self, key_material: &[u8]) -> CoreResult<Vec<u8>>;
    fn unprotect(&self, protected: &[u8]) -> CoreResult<SecretBytes>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassphraseConfig {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl Default for PassphraseConfig {
    fn default() -> Self {
        Self {
            memory_kib: 65_536,
            iterations: 3,
            parallelism: 1,
        }
    }
}

impl PassphraseConfig {
    pub fn fast_for_tests() -> Self {
        Self {
            memory_kib: 1024,
            iterations: 1,
            parallelism: 1,
        }
    }

    fn validate(self) -> CoreResult<()> {
        let valid = (8..=1_048_576).contains(&self.memory_kib)
            && (1..=20).contains(&self.iterations)
            && (1..=8).contains(&self.parallelism);
        if valid {
            Ok(())
        } else {
            Err(CoreError::InvalidInput("invalid_kdf_parameters".into()))
        }
    }
}

fn derive_key(
    passphrase: &str,
    salt: &[u8; SALT_LEN],
    config: PassphraseConfig,
) -> CoreResult<MasterKey> {
    config.validate()?;
    let params = Params::new(
        config.memory_kib,
        config.iterations,
        config.parallelism,
        Some(MASTER_KEY_LEN),
    )
    .map_err(|_| CoreError::InvalidInput("invalid_kdf_parameters".into()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut bytes = [0_u8; MASTER_KEY_LEN];
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut bytes)
        .map_err(|_| CoreError::Unavailable("key_derivation_failed".into()))?;
    Ok(MasterKey::from_bytes(bytes))
}

fn validate_passphrase(passphrase: &str) -> CoreResult<()> {
    if passphrase.len() < MIN_PASSPHRASE_LEN {
        Err(CoreError::InvalidInput("passphrase_too_short".into()))
    } else {
        Ok(())
    }
}

fn key_header(config: PassphraseConfig, salt: &[u8; SALT_LEN]) -> Vec<u8> {
    let mut header = Vec::with_capacity(KEY_HEADER_LEN);
    header.extend_from_slice(KEY_MAGIC);
    header.extend_from_slice(&config.memory_kib.to_le_bytes());
    header.extend_from_slice(&config.iterations.to_le_bytes());
    header.extend_from_slice(&config.parallelism.to_le_bytes());
    header.extend_from_slice(salt);
    header
}

fn parse_key_header(envelope: &[u8]) -> CoreResult<(PassphraseConfig, [u8; SALT_LEN])> {
    if envelope.len() < KEY_HEADER_LEN + FIELD_OVERHEAD
        || &envelope[..4] != KEY_MAGIC
        || &envelope[KEY_HEADER_LEN..KEY_HEADER_LEN + 4] != FIELD_MAGIC
    {
        return Err(CoreError::InvalidInput("invalid_key_envelope".into()));
    }
    let read = |offset: usize| {
        u32::from_le_bytes(envelope[offset..offset + 4].try_into().expect("four bytes"))
    };
    let config = PassphraseConfig {
        memory_kib: read(4),
        iterations: read(8),
        parallelism: read(12),
    };
    config.validate()?;
    let mut salt = [0_u8; SALT_LEN];
    salt.copy_from_slice(&envelope[16..KEY_HEADER_LEN]);
    Ok((config, salt))
}

/// Returns the lowercase hex SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;

    let digest = Sha256::digest(data);
    hex::encode(digest)
}

/// Encrypts `plaintext` with an Argon2id-derived key and XChaCha20-Poly1305,
/// binding both the KDF header and caller-supplied `aad` into authentication.
pub fn encrypt_with_passphrase(
    plaintext: &[u8],
    passphrase: &str,
    aad: &[u8],
    config: PassphraseConfig,
) -> CoreResult<Vec<u8>> {
    validate_passphrase(passphrase)?;
    config.validate()?;
    let mut salt = [0_u8; SALT_LEN];
    getrandom::getrandom(&mut salt)
        .map_err(|_| CoreError::Unavailable("random_source_unavailable".into()))?;
    let derivation_key = derive_key(passphrase, &salt, config)?;
    let header = key_header(config, &salt);
    let mut full_aad = Vec::with_capacity(header.len() + aad.len());
    full_aad.extend_from_slice(&header);
    full_aad.extend_from_slice(aad);
    let encrypted = FieldCipher::new(&derivation_key).encrypt(plaintext, &full_aad)?;
    let mut envelope = Vec::with_capacity(header.len() + encrypted.len());
    envelope.extend_from_slice(&header);
    envelope.extend_from_slice(&encrypted);
    Ok(envelope)
}

/// Decrypts an envelope created by [`encrypt_with_passphrase`], rejecting wrong
/// passphrases, tampered headers/KDF params, wrong AAD, or modified ciphertext.
pub fn decrypt_with_passphrase(
    envelope: &[u8],
    passphrase: &str,
    aad: &[u8],
) -> CoreResult<SecretBytes> {
    let (config, salt) = parse_key_header(envelope)?;
    let derivation_key = derive_key(passphrase, &salt, config)?;
    let mut full_aad = Vec::with_capacity(KEY_HEADER_LEN + aad.len());
    full_aad.extend_from_slice(&envelope[..KEY_HEADER_LEN]);
    full_aad.extend_from_slice(aad);
    FieldCipher::new(&derivation_key)
        .decrypt(&envelope[KEY_HEADER_LEN..], &full_aad)
        .map_err(|_| CoreError::PermissionDenied("invalid_passphrase_or_corrupt_archive".into()))
}

fn wrap_master_key(
    key: &MasterKey,
    passphrase: &str,
    config: PassphraseConfig,
) -> CoreResult<Vec<u8>> {
    validate_passphrase(passphrase)?;
    config.validate()?;
    let mut salt = [0_u8; SALT_LEN];
    getrandom::getrandom(&mut salt)
        .map_err(|_| CoreError::Unavailable("random_source_unavailable".into()))?;
    let derivation_key = derive_key(passphrase, &salt, config)?;
    let header = key_header(config, &salt);
    let encrypted_key = FieldCipher::new(&derivation_key).encrypt(key.as_bytes(), &header)?;
    let mut envelope = Vec::with_capacity(header.len() + encrypted_key.len());
    envelope.extend_from_slice(&header);
    envelope.extend_from_slice(&encrypted_key);
    Ok(envelope)
}

fn unwrap_master_key(envelope: &[u8], passphrase: &str) -> CoreResult<MasterKey> {
    let (config, salt) = parse_key_header(envelope)?;
    let derivation_key = derive_key(passphrase, &salt, config)?;
    let cipher = FieldCipher::new(&derivation_key);
    let plaintext = cipher
        .decrypt(&envelope[KEY_HEADER_LEN..], &envelope[..KEY_HEADER_LEN])
        .map_err(|_| CoreError::PermissionDenied("invalid_passphrase_or_corrupt_key".into()))?;
    let bytes: [u8; MASTER_KEY_LEN] = plaintext
        .as_slice()
        .try_into()
        .map_err(|_| CoreError::PermissionDenied("invalid_passphrase_or_corrupt_key".into()))?;
    Ok(MasterKey::from_bytes(bytes))
}

pub struct PassphraseKeyProvider {
    wrapped_key: Vec<u8>,
    unlocked: RwLock<Option<MasterKey>>,
    presence: Option<Arc<dyn UserPresenceVerifier>>,
}

impl PassphraseKeyProvider {
    pub fn create(passphrase: &str) -> CoreResult<Self> {
        Self::create_with_config(passphrase, PassphraseConfig::default())
    }

    pub fn create_with_config(passphrase: &str, config: PassphraseConfig) -> CoreResult<Self> {
        let key = MasterKey::generate()?;
        Self::create_from_master_key(&key, passphrase, config)
    }

    pub fn create_from_master_key(
        key: &MasterKey,
        passphrase: &str,
        config: PassphraseConfig,
    ) -> CoreResult<Self> {
        let wrapped_key = wrap_master_key(key, passphrase, config)?;
        Self::from_wrapped(wrapped_key)
    }

    pub fn from_wrapped(wrapped_key: Vec<u8>) -> CoreResult<Self> {
        parse_key_header(&wrapped_key)?;
        Ok(Self {
            wrapped_key,
            unlocked: RwLock::new(None),
            presence: None,
        })
    }

    pub fn load_from_file(path: &std::path::Path) -> CoreResult<Self> {
        Self::from_wrapped(std::fs::read(path)?)
    }

    pub fn save_wrapped(&self, path: &std::path::Path) -> CoreResult<()> {
        crate::fsutil::atomic_write(path, &self.wrapped_key)
    }

    pub fn wrapped_key_bytes(&self) -> &[u8] {
        &self.wrapped_key
    }

    pub fn with_presence(mut self, verifier: Arc<dyn UserPresenceVerifier>) -> Self {
        self.presence = Some(verifier);
        self
    }

    pub fn unlock(&self, passphrase: &str) -> CoreResult<()> {
        require_presence(
            self.presence.as_deref(),
            "Unlock ThenDock encrypted history",
        )?;
        let key = unwrap_master_key(&self.wrapped_key, passphrase)?;
        let mut slot = self
            .unlocked
            .write()
            .map_err(|_| CoreError::Unavailable("key_state_unavailable".into()))?;
        *slot = Some(key);
        Ok(())
    }

    pub fn lock(&self) {
        if let Ok(mut slot) = self.unlocked.write() {
            *slot = None;
        }
    }
}

impl KeyProvider for PassphraseKeyProvider {
    fn is_unlocked(&self) -> bool {
        self.unlocked
            .read()
            .map(|slot| slot.is_some())
            .unwrap_or(false)
    }

    fn current_key(&self) -> CoreResult<MasterKey> {
        let slot = self
            .unlocked
            .read()
            .map_err(|_| CoreError::Unavailable("key_state_unavailable".into()))?;
        slot.as_ref()
            .cloned()
            .ok_or_else(|| CoreError::PermissionDenied("key_locked".into()))
    }

    fn lock(&self) {
        PassphraseKeyProvider::lock(self);
    }
}

pub struct ProtectedKeyProvider {
    protector: Arc<dyn KeyProtector>,
    protected_key: Vec<u8>,
    unlocked: RwLock<Option<MasterKey>>,
    presence: Option<Arc<dyn UserPresenceVerifier>>,
}

impl ProtectedKeyProvider {
    pub fn create(protector: Arc<dyn KeyProtector>) -> CoreResult<Self> {
        let key = MasterKey::generate()?;
        Self::from_master_key(protector, &key)
    }

    pub fn from_master_key(protector: Arc<dyn KeyProtector>, key: &MasterKey) -> CoreResult<Self> {
        let protected_key = protector.protect(key.as_bytes())?;
        Ok(Self {
            protector,
            protected_key,
            unlocked: RwLock::new(None),
            presence: None,
        })
    }

    pub fn from_protected(protector: Arc<dyn KeyProtector>, protected_key: Vec<u8>) -> Self {
        Self {
            protector,
            protected_key,
            unlocked: RwLock::new(None),
            presence: None,
        }
    }

    pub fn with_presence(mut self, verifier: Arc<dyn UserPresenceVerifier>) -> Self {
        self.presence = Some(verifier);
        self
    }

    pub fn protected_key_bytes(&self) -> &[u8] {
        &self.protected_key
    }

    pub fn unlock(&self) -> CoreResult<()> {
        require_presence(
            self.presence.as_deref(),
            "Unlock ThenDock encrypted history",
        )?;
        let plaintext = self.protector.unprotect(&self.protected_key)?;
        let bytes: [u8; MASTER_KEY_LEN] = plaintext
            .as_slice()
            .try_into()
            .map_err(|_| CoreError::InvalidInput("invalid_master_key_length".into()))?;
        let mut slot = self
            .unlocked
            .write()
            .map_err(|_| CoreError::Unavailable("key_state_unavailable".into()))?;
        *slot = Some(MasterKey::from_bytes(bytes));
        Ok(())
    }

    pub fn lock(&self) {
        if let Ok(mut slot) = self.unlocked.write() {
            *slot = None;
        }
    }
}

impl KeyProvider for ProtectedKeyProvider {
    fn is_unlocked(&self) -> bool {
        self.unlocked
            .read()
            .map(|slot| slot.is_some())
            .unwrap_or(false)
    }

    fn current_key(&self) -> CoreResult<MasterKey> {
        let slot = self
            .unlocked
            .read()
            .map_err(|_| CoreError::Unavailable("key_state_unavailable".into()))?;
        slot.as_ref()
            .cloned()
            .ok_or_else(|| CoreError::PermissionDenied("key_locked".into()))
    }

    fn lock(&self) {
        ProtectedKeyProvider::lock(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passphrase_envelope_roundtrips_and_rejects_tamper_wrong_passphrase_and_aad() {
        let plaintext = b"synthetic-backup-payload";
        let aad = b"thendock:backup:v1";
        let envelope = encrypt_with_passphrase(
            plaintext,
            "strong-synthetic-pass",
            aad,
            PassphraseConfig::fast_for_tests(),
        )
        .expect("encrypt");
        let recovered =
            decrypt_with_passphrase(&envelope, "strong-synthetic-pass", aad).expect("decrypt");
        assert_eq!(recovered.as_slice(), plaintext);

        assert!(decrypt_with_passphrase(&envelope, "wrong-synthetic-pass", aad).is_err());
        assert!(decrypt_with_passphrase(&envelope, "strong-synthetic-pass", b"wrong-aad").is_err());

        let mut tampered_body = envelope.clone();
        let last = tampered_body.len() - 1;
        tampered_body[last] ^= 0x01;
        assert!(decrypt_with_passphrase(&tampered_body, "strong-synthetic-pass", aad).is_err());

        let mut tampered_header = envelope;
        tampered_header[18] ^= 0x01; // flip salt byte
        assert!(decrypt_with_passphrase(&tampered_header, "strong-synthetic-pass", aad).is_err());

        let digest = sha256_hex(b"abc");
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn create_from_master_key_re_wraps_same_key_under_new_passphrase() {
        let key = MasterKey::from_bytes([42; MASTER_KEY_LEN]);
        let provider = PassphraseKeyProvider::create_from_master_key(
            &key,
            "migrated-passphrase",
            PassphraseConfig::fast_for_tests(),
        )
        .expect("wrap");
        assert!(!provider.is_unlocked());
        assert!(provider.unlock("wrong-passphrase").is_err());
        provider.unlock("migrated-passphrase").expect("unlock");
        assert_eq!(
            provider.current_key().unwrap().to_secret_bytes().as_slice(),
            &[42; MASTER_KEY_LEN]
        );
    }
}
