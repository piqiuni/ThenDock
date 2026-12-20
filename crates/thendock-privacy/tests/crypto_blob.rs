use std::sync::Arc;

use tempfile::tempdir;
use thendock_core::{BlobStore, CoreError};
use thendock_privacy::KeyProvider;
#[cfg(windows)]
use thendock_privacy::{DpapiKeyProtector, KeyProtector};
use thendock_privacy::{
    EncryptedBlobStore, EncryptedJsonStore, EncryptedTempStore, FieldCipher, MasterKey,
    PassphraseConfig, PassphraseKeyProvider, PresenceVerification, ProtectedKeyProvider,
    SecretBytes, UserPresenceVerifier,
};

const SECRET: &[u8] = b"SYNTHETIC-PROMPT-SECRET-42";

#[test]
fn field_cipher_uses_random_nonces_and_rejects_wrong_context_or_tampering() {
    let key = MasterKey::generate().unwrap();
    let cipher = FieldCipher::new(&key);
    let first = cipher.encrypt(SECRET, b"synthetic-aad").unwrap();
    let second = cipher.encrypt(SECRET, b"synthetic-aad").unwrap();
    assert_ne!(first, second);
    assert!(!first.windows(SECRET.len()).any(|window| window == SECRET));
    assert_eq!(
        cipher.decrypt(&first, b"synthetic-aad").unwrap().as_slice(),
        SECRET
    );
    assert!(matches!(
        cipher.decrypt(&first, b"wrong-aad"),
        Err(CoreError::PermissionDenied(_))
    ));
    let mut tampered = first.clone();
    *tampered.last_mut().unwrap() ^= 0x01;
    assert!(cipher.decrypt(&tampered, b"synthetic-aad").is_err());
    let other = FieldCipher::new(&MasterKey::generate().unwrap());
    assert!(other.decrypt(&first, b"synthetic-aad").is_err());
}

#[test]
fn field_cipher_keyed_digest_is_stable_domain_separated_and_keyed() {
    let key = MasterKey::generate().unwrap();
    let cipher = FieldCipher::new(&key);
    let first = cipher.keyed_digest(b"domain-a", b"same-input").unwrap();
    assert_eq!(
        first,
        cipher.keyed_digest(b"domain-a", b"same-input").unwrap()
    );
    assert_ne!(
        first,
        cipher.keyed_digest(b"domain-b", b"same-input").unwrap()
    );
    assert_ne!(
        first,
        cipher.keyed_digest(b"domain-a", b"other-input").unwrap()
    );
    let other = FieldCipher::new(&MasterKey::generate().unwrap());
    assert_ne!(
        first,
        other.keyed_digest(b"domain-a", b"same-input").unwrap()
    );
}

fn unlocked_provider(passphrase: &str) -> Arc<PassphraseKeyProvider> {
    let provider = Arc::new(
        PassphraseKeyProvider::create_with_config(passphrase, PassphraseConfig::fast_for_tests())
            .unwrap(),
    );
    provider.unlock(passphrase).unwrap();
    provider
}

fn assert_directory_has_no_secret(root: &std::path::Path, secret: &[u8]) {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                let bytes = std::fs::read(entry.path()).unwrap();
                assert!(!bytes.windows(secret.len()).any(|window| window == secret));
            }
        }
    }
}

#[test]
fn passphrase_provider_requires_unlock_and_persists_wrapped_key() {
    let passphrase = "correct horse synthetic battery";
    let provider =
        PassphraseKeyProvider::create_with_config(passphrase, PassphraseConfig::fast_for_tests())
            .unwrap();
    assert!(!provider.is_unlocked());
    assert!(matches!(
        provider.current_key(),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(provider.unlock("wrong synthetic passphrase").is_err());
    assert!(!provider.is_unlocked());
    provider.unlock(passphrase).unwrap();
    assert!(provider.is_unlocked());
    let encrypted = FieldCipher::new(&provider.current_key().unwrap())
        .encrypt(SECRET, b"provider-test")
        .unwrap();
    let directory = tempdir().unwrap();
    let path = directory.path().join("synthetic-key.tdk");
    provider.save_wrapped(&path).unwrap();
    let loaded = PassphraseKeyProvider::load_from_file(&path).unwrap();
    assert!(!loaded.is_unlocked());
    loaded.unlock(passphrase).unwrap();
    assert_eq!(
        FieldCipher::new(&loaded.current_key().unwrap())
            .decrypt(&encrypted, b"provider-test")
            .unwrap()
            .as_slice(),
        SECRET
    );
    loaded.lock();
    assert!(loaded.current_key().is_err());
    assert!(PassphraseKeyProvider::create("short").is_err());
}

#[test]
fn encrypted_blob_store_requires_key_and_hides_plaintext_on_disk() {
    let passphrase = "synthetic blob passphrase";
    let provider = unlocked_provider(passphrase);
    let keys: Arc<dyn KeyProvider> = provider.clone();
    let directory = tempdir().unwrap();
    let root = directory.path().join("synthetic-blobs");
    let store = EncryptedBlobStore::new(root.clone(), keys);
    provider.lock();
    assert!(matches!(
        store.put("shot-001", SECRET),
        Err(CoreError::PermissionDenied(_))
    ));
    provider.unlock(passphrase).unwrap();
    store.put("shot-001", SECRET).unwrap();
    assert!(store.exists("shot-001").unwrap());
    assert_eq!(store.list_ids().unwrap(), vec!["shot-001"]);
    assert_directory_has_no_secret(&root, SECRET);
    assert_eq!(store.get("shot-001").unwrap(), SECRET);
    let replacement = b"SYNTHETIC-REPLACEMENT-73";
    store.put("shot-001", replacement).unwrap();
    assert_eq!(store.get("shot-001").unwrap(), replacement);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    std::fs::write(root.join("not-hex.tdf"), b"synthetic-unmanaged").unwrap();
    let nested = root.join("nested");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(nested.join("shot-002.tdf"), b"synthetic-nested").unwrap();
    assert_eq!(store.list_ids().unwrap(), vec!["shot-001"]);
    provider.lock();
    assert!(matches!(
        store.get("shot-001"),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.list_ids(),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(store.exists("shot-001").unwrap());
    provider.unlock(passphrase).unwrap();
    assert_directory_has_no_secret(&root, replacement);
    let blob_path = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.extension().and_then(|value| value.to_str()) == Some("tdf")
                && path.file_stem().and_then(|value| value.to_str()) != Some("not-hex")
        })
        .unwrap();
    let mut tampered = std::fs::read(&blob_path).unwrap();
    *tampered.last_mut().unwrap() ^= 0x01;
    std::fs::write(&blob_path, tampered).unwrap();
    assert!(matches!(
        store.get("shot-001"),
        Err(CoreError::PermissionDenied(_))
    ));
    assert_eq!(store.list_ids().unwrap(), vec!["shot-001"]);
    store.delete("shot-001").unwrap();
    assert!(!store.exists("shot-001").unwrap());
    assert!(store.list_ids().unwrap().is_empty());
    store.delete("shot-001").unwrap();
    store.put("shot-001", SECRET).unwrap();
    let wrong = unlocked_provider("different synthetic passphrase");
    let wrong_keys: Arc<dyn KeyProvider> = wrong;
    let wrong_store = EncryptedBlobStore::new(root, wrong_keys);
    assert!(matches!(
        wrong_store.get("shot-001"),
        Err(CoreError::PermissionDenied(_))
    ));
}

#[test]
fn encrypted_temp_store_encrypts_disk_content_and_removes_artifacts() {
    let passphrase = "synthetic temp passphrase";
    let provider = unlocked_provider(passphrase);
    let keys: Arc<dyn KeyProvider> = provider.clone();
    let directory = tempdir().unwrap();
    let root = directory.path().join("synthetic-temp");
    let store = EncryptedTempStore::new(root.clone(), keys);
    let artifact = store.create_temp(SECRET).unwrap();
    assert_eq!(artifact.read().unwrap(), SECRET);
    assert_directory_has_no_secret(&root, SECRET);
    provider.lock();
    assert!(artifact.read().is_err());
    let artifact_path = artifact.path().to_path_buf();
    drop(artifact);
    assert!(!artifact_path.exists());
    provider.unlock(passphrase).unwrap();
    let first = store.create_temp(SECRET).unwrap();
    let second = store.create_temp(b"SECOND-TEMP-SECRET").unwrap();
    assert_eq!(store.purge_all().unwrap(), 2);
    drop(first);
    drop(second);
}

#[test]
fn encrypted_json_store_protects_records_and_indexes_across_restart() {
    let passphrase = "synthetic record passphrase";
    let provider = unlocked_provider(passphrase);
    let keys: Arc<dyn KeyProvider> = provider.clone();
    let directory = tempdir().unwrap();
    let key_path = directory.path().join("synthetic-keys.tdk");
    provider.save_wrapped(&key_path).unwrap();
    let records = directory.path().join("synthetic-records");
    let index = directory.path().join("synthetic-index");
    let record_store = EncryptedJsonStore::new(records.clone(), keys.clone());
    let index_store = EncryptedJsonStore::new(index.clone(), keys);
    let secret_title = "SYNTHETIC-RECORD-SECRET-931";
    let secret_index = "SYNTHETIC-INDEX-SECRET-417";
    let record = serde_json::json!({"title": secret_title, "body": "private draft"});
    let entry = serde_json::json!({"text": secret_index});
    record_store.put("obs-safe-1", &record).unwrap();
    index_store.put("idx-safe-1", &entry).unwrap();
    assert_directory_has_no_secret(&records, secret_title.as_bytes());
    assert_directory_has_no_secret(&index, secret_index.as_bytes());
    provider.lock();
    assert!(matches!(
        record_store.get::<serde_json::Value>("obs-safe-1"),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        index_store.list_ids(),
        Err(CoreError::PermissionDenied(_))
    ));

    let restarted = PassphraseKeyProvider::load_from_file(&key_path).unwrap();
    assert!(restarted.current_key().is_err());
    restarted.unlock(passphrase).unwrap();
    let restarted: Arc<dyn KeyProvider> = Arc::new(restarted);
    let records_after = EncryptedJsonStore::new(records, restarted.clone());
    let index_after = EncryptedJsonStore::new(index, restarted);
    assert_eq!(
        records_after
            .get::<serde_json::Value>("obs-safe-1")
            .unwrap(),
        record
    );
    assert_eq!(records_after.list_ids().unwrap(), vec!["obs-safe-1"]);
    assert_eq!(
        index_after.get::<serde_json::Value>("idx-safe-1").unwrap(),
        entry
    );
    records_after.delete("obs-safe-1").unwrap();
    index_after.delete("idx-safe-1").unwrap();
    assert!(!records_after.exists("obs-safe-1").unwrap());
    assert!(matches!(
        index_after.get::<serde_json::Value>("idx-safe-1"),
        Err(CoreError::NotFound(_))
    ));
}

#[cfg(windows)]
#[test]
fn dpapi_protector_roundtrips_synthetic_key_material() {
    let protector = DpapiKeyProtector::new();
    let protected = protector.protect(SECRET).unwrap();
    assert!(!protected
        .windows(SECRET.len())
        .any(|window| window == SECRET));
    assert_eq!(protector.unprotect(&protected).unwrap().as_slice(), SECRET);
    let wrong_entropy = DpapiKeyProtector::with_entropy(b"different-entropy".to_vec());
    assert!(matches!(
        wrong_entropy.unprotect(&protected),
        Err(CoreError::PermissionDenied(_))
    ));
}

struct FakeProtector;

impl thendock_privacy::KeyProtector for FakeProtector {
    fn protect(&self, key_material: &[u8]) -> thendock_core::CoreResult<Vec<u8>> {
        Ok(key_material.iter().map(|byte| byte ^ 0xA5).collect())
    }

    fn unprotect(&self, protected: &[u8]) -> thendock_core::CoreResult<SecretBytes> {
        Ok(SecretBytes::new(
            protected.iter().map(|byte| byte ^ 0xA5).collect(),
        ))
    }
}

struct FixedPresence(PresenceVerification);

impl UserPresenceVerifier for FixedPresence {
    fn verify(&self, _reason: &str) -> PresenceVerification {
        self.0
    }
}

#[test]
fn protected_provider_requires_presence_when_verifier_denies_or_is_unavailable() {
    let protector = Arc::new(FakeProtector);
    let primary = ProtectedKeyProvider::create(protector.clone())
        .unwrap()
        .with_presence(Arc::new(FixedPresence(PresenceVerification::Denied)));
    assert!(matches!(
        primary.unlock(),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(!primary.is_unlocked());
    let unavailable = ProtectedKeyProvider::from_protected(
        protector.clone(),
        primary.protected_key_bytes().to_vec(),
    )
    .with_presence(Arc::new(FixedPresence(PresenceVerification::Unavailable)));
    assert!(matches!(
        unavailable.unlock(),
        Err(CoreError::Unavailable(_))
    ));
    let allowed =
        ProtectedKeyProvider::from_protected(protector, primary.protected_key_bytes().to_vec())
            .with_presence(Arc::new(FixedPresence(PresenceVerification::Verified)));
    allowed.unlock().unwrap();
    assert!(allowed.is_unlocked());
    assert!(allowed.current_key().is_ok());
    allowed.lock();
    assert!(!allowed.is_unlocked());
}
