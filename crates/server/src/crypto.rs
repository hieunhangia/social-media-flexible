use aes::Aes256;
use aes::cipher::BlockDecryptMut;
use aes::cipher::BlockEncryptMut;
use aes::cipher::KeyIvInit;
use aes::cipher::block_padding::Pkcs7;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::Hmac;
use hmac::Mac;
use sha2::Digest;
use sha2::Sha256;
use uuid::Uuid;

use smf_core::core::error::AppError;

type HmacSha256 = Hmac<Sha256>;
type Aes256CbcEnc = cbc::Encryptor<Aes256>;
type Aes256CbcDec = cbc::Decryptor<Aes256>;

const COOKIE_ENC_DOMAIN: &[u8] = b"smf-cookie-enc-v1:";
const COOKIE_MAC_DOMAIN: &[u8] = b"smf-cookie-mac-v1:";
const ENVELOPE_PREFIX: &str = "v1";
const ENVELOPE_MAC_TAG: &[u8] = b"v1:";

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let lhs = a.get(i).copied().unwrap_or(0);
        let rhs = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(lhs ^ rhs);
    }
    diff == 0
}

pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    hasher.finalize().into()
}

pub fn sha256_hex(input: &[u8]) -> String {
    let digest = sha256_bytes(input);
    hex_encode(&digest)
}

pub fn random_token_b64url() -> String {
    let mut buf = [0u8; 32];
    buf[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    buf[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn sign_hmac_b64url(secret: &str, domain: &[u8], message: &[u8]) -> String {
    let key = derive_key(secret, domain);
    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC accepts any key length");
    mac.update(message);
    let digest = mac.finalize().into_bytes();
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn verify_hmac_b64url(secret: &str, domain: &[u8], message: &[u8], sig_b64: &str) -> bool {
    let expected = sign_hmac_b64url(secret, domain, message);
    constant_time_eq(sig_b64.as_bytes(), expected.as_bytes())
}

pub fn encrypt_at_rest(secret: &str, plaintext: &str) -> Result<String, AppError> {
    let enc_key = derive_key(secret, COOKIE_ENC_DOMAIN);
    let mac_key = derive_key(secret, COOKIE_MAC_DOMAIN);
    let iv = *Uuid::new_v4().as_bytes();

    let pt = plaintext.as_bytes();
    let padded_len = pt.len() + (16 - (pt.len() % 16));
    let mut buf = vec![0u8; padded_len];
    buf[..pt.len()].copy_from_slice(pt);
    let written = Aes256CbcEnc::new((&enc_key).into(), (&iv).into())
        .encrypt_padded_mut::<Pkcs7>(&mut buf, pt.len())
        .map_err(|_| AppError::Internal("failed to encrypt secret".to_owned()))?
        .len();
    buf.truncate(written);

    let mut mac = HmacSha256::new_from_slice(&mac_key).expect("HMAC accepts any key length");
    mac.update(ENVELOPE_MAC_TAG);
    mac.update(&iv);
    mac.update(&buf);
    let tag = mac.finalize().into_bytes();

    Ok(format!(
        "{ENVELOPE_PREFIX}:{}:{}:{}",
        URL_SAFE_NO_PAD.encode(iv),
        URL_SAFE_NO_PAD.encode(&buf),
        URL_SAFE_NO_PAD.encode(tag),
    ))
}

pub fn decrypt_at_rest(secret: &str, encoded: &str) -> Result<String, AppError> {
    let mut parts = encoded.split(':');
    let Some(version) = parts.next() else {
        return Err(AppError::Internal("invalid encrypted envelope".to_owned()));
    };
    let Some(iv_b64) = parts.next() else {
        return Err(AppError::Internal("invalid encrypted envelope".to_owned()));
    };
    let Some(ct_b64) = parts.next() else {
        return Err(AppError::Internal("invalid encrypted envelope".to_owned()));
    };
    let Some(mac_b64) = parts.next() else {
        return Err(AppError::Internal("invalid encrypted envelope".to_owned()));
    };
    if version != ENVELOPE_PREFIX || parts.next().is_some() {
        return Err(AppError::Internal("unsupported encrypted envelope".to_owned()));
    }

    let iv_vec = URL_SAFE_NO_PAD
        .decode(iv_b64)
        .map_err(|_| AppError::Internal("invalid encrypted IV".to_owned()))?;
    let iv: [u8; 16] = iv_vec
        .try_into()
        .map_err(|_| AppError::Internal("invalid encrypted IV length".to_owned()))?;
    let mut ct = URL_SAFE_NO_PAD
        .decode(ct_b64)
        .map_err(|_| AppError::Internal("invalid encrypted payload".to_owned()))?;
    if ct.is_empty() || !ct.len().is_multiple_of(16) {
        return Err(AppError::Internal(
            "invalid encrypted payload length".to_owned(),
        ));
    }
    let provided_tag = URL_SAFE_NO_PAD
        .decode(mac_b64)
        .map_err(|_| AppError::Internal("invalid encrypted MAC".to_owned()))?;

    let mac_key = derive_key(secret, COOKIE_MAC_DOMAIN);
    let mut mac = HmacSha256::new_from_slice(&mac_key).expect("HMAC accepts any key length");
    mac.update(ENVELOPE_MAC_TAG);
    mac.update(&iv);
    mac.update(&ct);
    let expected_tag = mac.finalize().into_bytes();
    if !constant_time_eq(&provided_tag, &expected_tag) {
        return Err(AppError::Internal(
            "encrypted payload integrity check failed".to_owned(),
        ));
    }

    let enc_key = derive_key(secret, COOKIE_ENC_DOMAIN);
    let pt_len = Aes256CbcDec::new((&enc_key).into(), (&iv).into())
        .decrypt_padded_mut::<Pkcs7>(&mut ct)
        .map_err(|_| AppError::Internal("failed to decrypt payload".to_owned()))?
        .len();
    ct.truncate(pt_len);

    String::from_utf8(ct).map_err(|_| AppError::Internal("decrypted payload is not UTF-8".to_owned()))
}

fn derive_key(secret: &str, domain: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(secret.as_bytes());
    hasher.finalize().into()
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_compares_bytes() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreu"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn encrypt_decrypt_roundtrip_and_tamper_detection() {
        let secret = "super-strong-test-session-secret";
        let plaintext = "smfc1:eyJ2IjoxLCJjb29raWVzIjpbXX0";

        let enc = encrypt_at_rest(secret, plaintext).expect("encrypt");
        assert!(enc.starts_with("v1:"));
        assert!(!enc.contains(plaintext));

        let dec = decrypt_at_rest(secret, &enc).expect("decrypt");
        assert_eq!(dec, plaintext);

        // Wrong secret fails MAC verification
        assert!(decrypt_at_rest("wrong-secret-0123456789", &enc).is_err());

        // Tampered ciphertext fails MAC verification
        let mut parts: Vec<&str> = enc.split(':').collect();
        let mutated = if parts[2].ends_with('A') {
            format!("{}B", &parts[2][..parts[2].len() - 1])
        } else {
            format!("{}A", &parts[2][..parts[2].len() - 1])
        };
        parts[2] = &mutated;
        assert!(decrypt_at_rest(secret, &parts.join(":")).is_err());

        // Random IV produces distinct ciphertexts
        let enc2 = encrypt_at_rest(secret, plaintext).expect("encrypt 2");
        assert_ne!(enc, enc2);
        assert_eq!(decrypt_at_rest(secret, &enc2).expect("decrypt 2"), plaintext);
    }
}
