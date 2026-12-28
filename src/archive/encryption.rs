//! SQLCipher archive storage and Windows Credential Manager key handling.
//!
//! The archive is always encrypted at rest. Its 32-byte key lives in Windows
//! Credential Manager under a service name unique to Niwami2 and an identity
//! derived from the archive's folder (a digest, never a user path or phone
//! number). An existing archive is never silently re-keyed or replaced.

use std::{fmt::Write as _, fs, path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use keyring_core::api::CredentialStoreApi;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Windows Credential Manager service/target prefix for Niwami2.
const KEYRING_SERVICE: &str = "app.niwami.Niwami2";
const KEY_LEN: usize = 32;

/// Returns the archive key, creating and storing a fresh one only when no
/// archive data exists yet.
pub(super) fn key_for(archive_path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let dir = archive_path
        .parent()
        .context("Arsip tidak memiliki folder induk")?;
    fs::create_dir_all(dir).context("Tidak dapat membuat folder arsip")?;

    let store = platform_store()?;
    let entry = store
        .build(KEYRING_SERVICE, &identity_for(dir)?, None)
        .map_err(keyring_error)
        .context("Windows Credential Manager tidak dapat dibuka untuk kunci arsip")?;

    let has_data = archive_has_data(archive_path)?;
    match entry.get_secret() {
        Ok(secret) => {
            let secret = Zeroizing::new(secret);
            if secret.len() != KEY_LEN {
                ensure!(
                    !has_data,
                    "Kunci arsip di Windows Credential Manager rusak. Pulihkan kunci aslinya; arsip tidak diubah"
                );
                return create_key(&entry);
            }
            let mut key = Zeroizing::new([0u8; KEY_LEN]);
            key.copy_from_slice(&secret);
            Ok(key)
        }
        Err(keyring_core::Error::NoEntry) => {
            ensure!(
                !has_data,
                "Arsip terenkripsi tetapi kuncinya tidak ditemukan di Windows Credential Manager. Pulihkan kunci aslinya; arsip tidak diubah"
            );
            create_key(&entry)
        }
        Err(error) => Err(keyring_error(error)
            .context("Buka Windows Credential Manager lalu jalankan ulang Niwami2")),
    }
}

/// Applies the key and verifies that this build really has SQLCipher and that
/// the key opens the database. Must be called before any other statement.
pub(super) fn unlock(connection: &Connection, key: &[u8; KEY_LEN]) -> Result<()> {
    connection.pragma_update(None, "key", &*key_literal(key))?;

    let version: String = connection
        .query_row("PRAGMA cipher_version", [], |row| row.get(0))
        .context("Build ini tidak mendukung arsip terenkripsi (SQLCipher tidak tersedia)")?;
    ensure!(
        !version.is_empty(),
        "SQLCipher tidak tersedia pada build ini"
    );

    // Reading page 1 proves the key opens this database.
    connection
        .query_row("SELECT count(*) FROM sqlite_master", [], |row| {
            row.get::<_, i64>(0)
        })
        .context("Kunci arsip tidak cocok atau arsip rusak; arsip tidak diubah")?;

    connection.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(())
}

fn archive_has_data(path: &Path) -> Result<bool> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len() > 0),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("Tidak dapat memeriksa berkas arsip"),
    }
}

fn identity_for(dir: &Path) -> Result<String> {
    let canonical = dir
        .canonicalize()
        .context("Tidak dapat menentukan lokasi folder arsip")?;
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    let mut identity = String::with_capacity(8 + 64);
    identity.push_str("archive-");
    for byte in digest {
        write!(&mut identity, "{byte:02x}").expect("menulis ke String tidak gagal");
    }
    Ok(identity)
}

fn create_key(entry: &keyring_core::Entry) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    getrandom::fill(key.as_mut()).context("Tidak dapat membuat kunci arsip acak")?;
    entry
        .set_secret(key.as_ref())
        .map_err(keyring_error)
        .context("Tidak dapat menyimpan kunci arsip di Windows Credential Manager")?;
    // Read back before the key protects any history.
    let saved = Zeroizing::new(
        entry
            .get_secret()
            .map_err(keyring_error)
            .context("Tidak dapat memverifikasi kunci arsip yang disimpan")?,
    );
    ensure!(
        saved.as_slice() == key.as_ref(),
        "Windows Credential Manager tidak menyimpan kunci arsip"
    );
    Ok(key)
}

fn key_literal(key: &[u8; KEY_LEN]) -> Zeroizing<String> {
    let mut literal = Zeroizing::new(String::with_capacity(2 + KEY_LEN * 2 + 1));
    literal.push_str("x'");
    for byte in key {
        write!(&mut *literal, "{byte:02x}").expect("menulis ke String tidak gagal");
    }
    literal.push('\'');
    literal
}

fn platform_store() -> Result<Arc<dyn CredentialStoreApi>> {
    #[cfg(windows)]
    {
        let store = windows_native_keyring_store::Store::new()
            .map_err(keyring_error)
            .context("Buka Windows Credential Manager lalu jalankan ulang Niwami2")?;
        Ok(store as Arc<dyn CredentialStoreApi>)
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("Niwami2 Phase 1 hanya mendukung Windows")
    }
}

/// Describes the "Credential Manager is full" failure instead of repeating
/// the raw Windows error code twice.
fn keyring_error(error: keyring_core::Error) -> anyhow::Error {
    match &error {
        keyring_core::Error::PlatformFailure(inner)
            if inner.to_string().contains("Windows error code 8") =>
        {
            anyhow::anyhow!(
                "Windows Credential Manager penuh. Hapus kredensial yang tidak terpakai lalu coba lagi"
            )
        }
        _ => anyhow::anyhow!("{error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_literal_is_a_sqlcipher_blob() {
        let key = [0x0a; 32];
        let literal = key_literal(&key);
        assert!(literal.starts_with("x'"));
        assert!(literal.ends_with('\''));
        assert_eq!(literal.len(), 2 + KEY_LEN * 2 + 1);
        assert!(literal.contains("0a0a0a"));
    }

    #[test]
    fn identity_is_stable_for_the_same_folder() {
        let dir = tempfile::tempdir().unwrap();
        let first = identity_for(dir.path()).unwrap();
        let second = identity_for(dir.path()).unwrap();
        assert_eq!(first, second);
        assert!(first.starts_with("archive-"));
        assert_eq!(first.len(), 8 + 64);
        assert!(!first.contains(dir.path().to_string_lossy().as_ref()));
    }
}
