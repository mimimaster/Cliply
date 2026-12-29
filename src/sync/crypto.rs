use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

const ENVELOPE_MAGIC: &[u8; 4] = b"CLSY";
const ENVELOPE_VERSION: u8 = 2;
const MODE_STANDARD: u8 = 0;
const MODE_ENCRYPTED: u8 = 1;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const INTEGRITY_TAG_LEN: usize = 8;
const PBKDF2_ITERATIONS: u32 = 200_000;
pub const MIN_SYNC_PASSWORD_CHARS: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecryptError {
    /// Cloud contains an encrypted segment (`mode = 1`) while local device has no sync password set.
    PasswordRequired,
    /// Local device has a sync password set, but authentication failed (wrong password or tampered data).
    WrongPassword,
    /// Malformed or unsupported segment envelope.
    Corrupt(String),
}

impl std::fmt::Display for DecryptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PasswordRequired => {
                f.write_str("检测到已加密的云端数据，请开启「同步密码保护」并输入同步密码解锁")
            }
            Self::WrongPassword => f.write_str("同步密码不正确，请检查后重新输入"),
            Self::Corrupt(msg) => f.write_str(msg),
        }
    }
}

/// 256-bit end-to-end encryption key derived from the user's sync password (zeroed on drop).
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct MasterKey([u8; KEY_LEN]);

impl MasterKey {
    pub fn from_bytes(raw: [u8; KEY_LEN]) -> Self {
        Self(raw)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    /// Derives a deterministic 256-bit key from a user-chosen passphrase using RFC 2898
    /// PBKDF2-HMAC-SHA256 (200,000 iterations) bound to `provider_tag`.
    pub fn derive_from_passphrase(passphrase: &str, provider_tag: &str) -> Result<Self, String> {
        if passphrase.chars().count() < MIN_SYNC_PASSWORD_CHARS {
            return Err(format!("同步密码至少需要 {MIN_SYNC_PASSWORD_CHARS} 位"));
        }
        let salt = format!("cliply-sync-passphrase-v2|{provider_tag}");
        let mut derived = [0u8; KEY_LEN];
        pbkdf2_hmac_sha256(
            passphrase.as_bytes(),
            salt.as_bytes(),
            PBKDF2_ITERATIONS,
            &mut derived,
        );
        Ok(Self(derived))
    }

    pub fn to_secret_b64(&self) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.0)
    }

    pub fn from_secret_b64(encoded: &str) -> Result<Self, String> {
        let mut raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded.trim().as_bytes())
            .map_err(|_| "同步密钥解码失败".to_string())?;
        if raw.len() != KEY_LEN {
            raw.zeroize();
            return Err("同步密钥长度无效".to_string());
        }
        let mut arr = [0u8; KEY_LEN];
        arr.copy_from_slice(&raw);
        raw.zeroize();
        Ok(Self(arr))
    }

    /// Short non-reversible fingerprint used only to isolate local sync DB files when password changes.
    pub fn key_fingerprint(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"cliply-key-fp-v2:");
        h.update(self.0);
        let digest = h.finalize();
        let mut out = String::with_capacity(16);
        for b in &digest[..8] {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    pub fn encrypt_segment(
        &self,
        space_id: &str,
        segment_name: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, String> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce_bytes).map_err(|e| format!("生成加密随机数失败: {e}"))?;

        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.0));
        let aad = build_aad(space_id, segment_name);
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| "同步数据加密失败".to_string())?;

        let mut envelope = Vec::with_capacity(4 + 1 + 1 + NONCE_LEN + ciphertext.len());
        envelope.extend_from_slice(ENVELOPE_MAGIC);
        envelope.push(ENVELOPE_VERSION);
        envelope.push(MODE_ENCRYPTED);
        envelope.extend_from_slice(&nonce_bytes);
        envelope.extend_from_slice(&ciphertext);
        Ok(envelope)
    }

    pub fn decrypt_encrypted_envelope(
        &self,
        space_id: &str,
        segment_name: &str,
        envelope: &[u8],
    ) -> Result<Vec<u8>, DecryptError> {
        let header_len = 4 + 1 + 1 + NONCE_LEN;
        if envelope.len() <= header_len + 16 {
            return Err(DecryptError::Corrupt("密文数据长度不完整".to_string()));
        }
        let nonce = Nonce::from_slice(&envelope[6..6 + NONCE_LEN]);
        let ciphertext = &envelope[header_len..];
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.0));
        let aad = build_aad(space_id, segment_name);
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| DecryptError::WrongPassword)
    }
}

/// Segment envelope codec supporting Scheme 1:
/// - `Standard`: direct sync protected by the user's Google appDataFolder / Apple iCloud account
/// - `Passphrase`: optional end-to-end ChaCha20-Poly1305 encryption using the user's sync password
#[derive(Clone)]
pub enum SegmentCipher {
    Standard,
    Passphrase(MasterKey),
}

impl SegmentCipher {
    pub fn is_encrypted(&self) -> bool {
        matches!(self, Self::Passphrase(_))
    }

    pub fn mode_tag(&self) -> String {
        match self {
            Self::Standard => "std".to_string(),
            Self::Passphrase(k) => format!("enc-{}", k.key_fingerprint()),
        }
    }

    pub fn seal_segment(
        &self,
        space_id: &str,
        segment_name: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::Standard => {
                let tag = standard_integrity_tag(space_id, segment_name, plaintext);
                let mut envelope =
                    Vec::with_capacity(4 + 1 + 1 + INTEGRITY_TAG_LEN + plaintext.len());
                envelope.extend_from_slice(ENVELOPE_MAGIC);
                envelope.push(ENVELOPE_VERSION);
                envelope.push(MODE_STANDARD);
                envelope.extend_from_slice(&tag);
                envelope.extend_from_slice(plaintext);
                Ok(envelope)
            }
            Self::Passphrase(key) => key.encrypt_segment(space_id, segment_name, plaintext),
        }
    }

    pub fn open_segment(
        &self,
        space_id: &str,
        segment_name: &str,
        envelope: &[u8],
    ) -> Result<Vec<u8>, DecryptError> {
        if envelope.len() < 6 {
            return Err(DecryptError::Corrupt("同步分片长度不完整".to_string()));
        }
        if &envelope[0..4] != ENVELOPE_MAGIC {
            return Err(DecryptError::Corrupt(
                "不是有效的 Cliply 同步分片".to_string(),
            ));
        }
        if envelope[4] != ENVELOPE_VERSION {
            return Err(DecryptError::Corrupt(format!(
                "不支持的同步分片版本: {}",
                envelope[4]
            )));
        }
        let mode = envelope[5];
        match mode {
            MODE_STANDARD => {
                let header_len = 6 + INTEGRITY_TAG_LEN;
                if envelope.len() < header_len {
                    return Err(DecryptError::Corrupt("标准同步分片长度不完整".to_string()));
                }
                let stored_tag = &envelope[6..header_len];
                let payload = &envelope[header_len..];
                let expected = standard_integrity_tag(space_id, segment_name, payload);
                if stored_tag != expected {
                    return Err(DecryptError::Corrupt("同步分片完整性校验失败".to_string()));
                }
                Ok(payload.to_vec())
            }
            MODE_ENCRYPTED => match self {
                Self::Standard => Err(DecryptError::PasswordRequired),
                Self::Passphrase(key) => {
                    key.decrypt_encrypted_envelope(space_id, segment_name, envelope)
                }
            },
            other => Err(DecryptError::Corrupt(format!(
                "未知的同步加密模式: {other}"
            ))),
        }
    }
}

pub fn random_hex(num_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::getrandom(&mut buf).map_err(|e| format!("生成随机标识失败: {e}"))?;
    let mut out = String::with_capacity(num_bytes * 2);
    for b in buf {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn build_aad(space_id: &str, segment_name: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(16 + space_id.len() + segment_name.len());
    aad.extend_from_slice(b"cliply-sync-v2|");
    aad.extend_from_slice(space_id.as_bytes());
    aad.push(b'|');
    aad.extend_from_slice(segment_name.as_bytes());
    aad
}

fn standard_integrity_tag(
    space_id: &str,
    segment_name: &str,
    payload: &[u8],
) -> [u8; INTEGRITY_TAG_LEN] {
    let mut h = Sha256::new();
    h.update(b"cliply-sync-std-v2|");
    h.update(space_id.as_bytes());
    h.update(b"|");
    h.update(segment_name.as_bytes());
    h.update(b"|");
    h.update(payload);
    let digest = h.finalize();
    let mut tag = [0u8; INTEGRITY_TAG_LEN];
    tag.copy_from_slice(&digest[..INTEGRITY_TAG_LEN]);
    tag
}

/// Pure-Rust RFC 2104 HMAC-SHA256.
fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let result: [u8; 32] = outer.finalize().into();

    k_block.zeroize();
    ipad.zeroize();
    opad.zeroize();
    result
}

/// Pure-Rust RFC 2898 PBKDF2-HMAC-SHA256.
fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, output: &mut [u8]) {
    let mut block_index = 1u32;
    let mut offset = 0usize;
    while offset < output.len() {
        let mut salt_and_idx = Vec::with_capacity(salt.len() + 4);
        salt_and_idx.extend_from_slice(salt);
        salt_and_idx.extend_from_slice(&block_index.to_be_bytes());

        let mut u = hmac_sha256(password, &salt_and_idx);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha256(password, &u);
            for (ti, ui) in t.iter_mut().zip(u.iter()) {
                *ti ^= *ui;
            }
        }
        let take = (output.len() - offset).min(32);
        output[offset..offset + take].copy_from_slice(&t[..take]);
        offset += take;
        block_index = block_index.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_hmac_sha256_matches_rfc6070_test_vectors() {
        // RFC 6070 / RFC 7914 SHA-256 test vector: password="password", salt="salt", c=1, dkLen=32
        let mut out = [0u8; 32];
        pbkdf2_hmac_sha256(b"password", b"salt", 1, &mut out);
        assert_eq!(
            hex_encode(&out),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );

        // c=2
        pbkdf2_hmac_sha256(b"password", b"salt", 2, &mut out);
        assert_eq!(
            hex_encode(&out),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
    }

    #[test]
    fn passphrase_cipher_and_standard_envelope_handle_all_modes() {
        assert!(MasterKey::derive_from_passphrase("12345", "google_drive").is_err());

        let k1 = MasterKey::derive_from_passphrase("my-secret-pass", "google_drive").unwrap();
        let k1_again = MasterKey::derive_from_passphrase("my-secret-pass", "google_drive").unwrap();
        let k_other = MasterKey::derive_from_passphrase("wrong-password", "google_drive").unwrap();
        assert_eq!(k1.as_bytes(), k1_again.as_bytes());

        let plaintext = b"{\"ops\":[{\"plain_text\":\"secret pinned snippet\"}]}";

        // 1. Encrypted envelope: hides plaintext, rejects Standard with PasswordRequired, rejects wrong key with WrongPassword.
        let enc_cipher = SegmentCipher::Passphrase(k1);
        let ct = enc_cipher
            .seal_segment("cliplyv1", "seg-0001.cseg", plaintext)
            .unwrap();
        assert!(!ct.windows(6).any(|w| w == b"secret"));

        assert_eq!(
            SegmentCipher::Standard.open_segment("cliplyv1", "seg-0001.cseg", &ct),
            Err(DecryptError::PasswordRequired)
        );
        assert_eq!(
            SegmentCipher::Passphrase(k_other).open_segment("cliplyv1", "seg-0001.cseg", &ct),
            Err(DecryptError::WrongPassword)
        );
        assert_eq!(
            enc_cipher
                .open_segment("cliplyv1", "seg-0001.cseg", &ct)
                .unwrap(),
            plaintext
        );

        // 2. Standard envelope: readable by both Standard and Passphrase devices (seamless upgrade).
        let std_env = SegmentCipher::Standard
            .seal_segment("cliplyv1", "seg-0002.cseg", plaintext)
            .unwrap();
        assert_eq!(
            SegmentCipher::Standard
                .open_segment("cliplyv1", "seg-0002.cseg", &std_env)
                .unwrap(),
            plaintext
        );
        assert_eq!(
            enc_cipher
                .open_segment("cliplyv1", "seg-0002.cseg", &std_env)
                .unwrap(),
            plaintext
        );
    }

    fn hex_encode(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }
}
