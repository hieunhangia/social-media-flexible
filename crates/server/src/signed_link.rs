use hmac::Hmac;
use hmac::Mac;
use sha2::Digest;
use sha2::Sha256;
use uuid::Uuid;

use crate::crypto::constant_time_eq;
use crate::crypto::hex_encode;
use smf_core::core::error::AppError;
use smf_core::core::models::now_epoch_ms;

type HmacSha256 = Hmac<Sha256>;

const KEY_DOMAIN_PREFIX: &[u8] = b"smf-temp-link-v1:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkTarget {
    File { job_id: Uuid, index: usize },
    Archive { job_id: Uuid },
}

pub fn sign_link(signing_secret: &str, target: LinkTarget, exp_secs: i64) -> String {
    let message = canonical_message(target, exp_secs);
    let key = derive_key(signing_secret);
    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC accepts any key length");
    mac.update(message.as_bytes());
    let digest = mac.finalize().into_bytes();
    hex_encode(&digest)
}

pub fn verify_link(
    signing_secret: &str,
    target: LinkTarget,
    exp_secs: i64,
    sig_hex: &str,
) -> Result<(), AppError> {
    let sig_trimmed = sig_hex.trim();
    if sig_trimmed.len() != 64 || !sig_trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Unauthorized("invalid download signature".to_owned()));
    }

    let expected = sign_link(signing_secret, target, exp_secs);
    let provided_lower = sig_trimmed.to_ascii_lowercase();
    if !constant_time_eq(provided_lower.as_bytes(), expected.as_bytes()) {
        return Err(AppError::Unauthorized("invalid download signature".to_owned()));
    }

    let now_secs = now_epoch_ms() / 1000;
    if now_secs >= exp_secs {
        return Err(AppError::Gone("download link has expired".to_owned()));
    }

    Ok(())
}

fn derive_key(signing_secret: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(KEY_DOMAIN_PREFIX);
    hasher.update(signing_secret.as_bytes());
    hasher.finalize().into()
}

fn canonical_message(target: LinkTarget, exp_secs: i64) -> String {
    match target {
        LinkTarget::File { job_id, index } => format!("file:{job_id}:{index}:{exp_secs}"),
        LinkTarget::Archive { job_id } => format!("archive:{job_id}:{exp_secs}"),
    }
}
