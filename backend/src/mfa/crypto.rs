use std::fs;
use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use rand::RngCore;

/// Wraps the server-side AES-256-GCM key used to encrypt TOTP secrets at rest.
///
/// One key per Rav instance, stored as 32 raw bytes in `{data_dir}/.mfa_key`
/// with mode 640 (owner rw, group r - the backup user reads it via the
/// dedicated rav group). Generated on first use if the file does not exist.
/// Losing this file invalidates all enrolled TOTP secrets.
pub struct MfaCrypto {
    cipher: Aes256Gcm,
}

impl MfaCrypto {
    /// Load the key from `{data_dir}/.mfa_key`, creating it if absent.
    pub fn from_data_dir(data_dir: &str) -> Result<Self, String> {
        let key_path = Path::new(data_dir).join(".mfa_key");

        let key_bytes: Vec<u8> = match fs::read(&key_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut bytes = vec![0u8; 32];
                rand::rng().fill_bytes(&mut bytes);

                fs::create_dir_all(data_dir)
                    .map_err(|e| format!("Failed to create data dir: {e}"))?;

                // Mode 640 on Unix: owner rw, group r (the backup user reads
                // it via the dedicated rav group, not by owning it). Created
                // exclusively with that mode, never world-readable.
                match crate::link_proxy::write_new_secret_file(&key_path, &bytes, 0o640) {
                    Ok(()) => bytes,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => fs::read(&key_path)
                        .map_err(|e| format!("Failed to read MFA key file: {e}"))?,
                    Err(e) => return Err(format!("Failed to write MFA key file: {e}")),
                }
            }
            Err(e) => return Err(format!("Failed to read MFA key file: {e}")),
        };

        crate::link_proxy::tighten_secret_file(&key_path, 0o640, "the MFA key file");

        if key_bytes.len() != 32 {
            return Err(format!(
                "MFA key file has wrong length (got {}, expected 32)",
                key_bytes.len()
            ));
        }

        let key = Key::<Aes256Gcm>::from_slice(&key_bytes);
        Ok(Self {
            cipher: Aes256Gcm::new(key),
        })
    }

    /// Encrypt `plaintext` with a fresh random 12-byte nonce.
    /// Returns `(ciphertext_with_tag, nonce)`.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
        let mut nonce_bytes = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let ciphertext = self
            .cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| format!("AES-GCM encrypt failed: {e}"))?;

        Ok((ciphertext, nonce_bytes.to_vec()))
    }

    /// Decrypt `ciphertext` (including auth tag) with the given `nonce`.
    pub fn decrypt(&self, ciphertext: &[u8], nonce_bytes: &[u8]) -> Result<Vec<u8>, String> {
        if nonce_bytes.len() != 12 {
            return Err("Invalid nonce length".to_string());
        }
        let nonce = Nonce::from_slice(nonce_bytes);

        self.cipher
            .decrypt(nonce, ciphertext)
            .map_err(|_| "AES-GCM decrypt failed (wrong key or corrupted data)".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn mfa_key_is_created_at_0640_and_reused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_str().unwrap();
        MfaCrypto::from_data_dir(data).unwrap();
        let path = dir.path().join(".mfa_key");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
        // Loading the same key again works and leaves the file as it is.
        MfaCrypto::from_data_dir(data).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
        // An older key left world-readable is tightened on the read path.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        MfaCrypto::from_data_dir(data).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
    }
}
