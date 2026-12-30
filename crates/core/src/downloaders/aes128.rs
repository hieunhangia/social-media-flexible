use aes::Aes128;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};

use crate::core::error::AppError;

type Aes128CbcDec = cbc::Decryptor<Aes128>;
type Aes128CbcEnc = cbc::Encryptor<Aes128>;

/// Decrypts HLS AES-128-CBC ciphertext in place with strict PKCS#7 unpadding.
/// Automatically uses hardware AES-NI (x86_64) or ARMv8 Crypto Extensions when available.
pub fn decrypt_aes128_cbc_in_place(
    key: &[u8; 16],
    iv: &[u8; 16],
    buf: &mut Vec<u8>,
) -> Result<(), AppError> {
    if buf.is_empty() || !buf.len().is_multiple_of(16) {
        return Err(AppError::Download(format!(
            "invalid AES-128-CBC ciphertext length: {}",
            buf.len()
        )));
    }

    let plaintext_len = Aes128CbcDec::new(key.into(), iv.into())
        .decrypt_padded_mut::<Pkcs7>(buf)
        .map_err(|_| AppError::Download("invalid PKCS#7 padding in AES-128 segment".into()))?
        .len();
    buf.truncate(plaintext_len);
    Ok(())
}

/// Decrypts HLS AES-128-CBC ciphertext into a new buffer with strict PKCS#7 unpadding.
pub fn decrypt_aes128_cbc(
    key: &[u8; 16],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> Result<Vec<u8>, AppError> {
    let mut buf = ciphertext.to_vec();
    decrypt_aes128_cbc_in_place(key, iv, &mut buf)?;
    Ok(buf)
}

/// Encrypts plaintext with AES-128-CBC and PKCS#7 padding.
pub fn encrypt_aes128_cbc(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let out_len = plaintext.len() + (16 - (plaintext.len() % 16));
    let mut buf = vec![0u8; out_len];
    buf[..plaintext.len()].copy_from_slice(plaintext);
    let written = Aes128CbcEnc::new(key.into(), iv.into())
        .encrypt_padded_mut::<Pkcs7>(&mut buf, plaintext.len())
        .expect("pre-sized PKCS#7 buffer must fit ciphertext")
        .len();
    buf.truncate(written);
    buf
}

/// RFC 8216 §5.2 default IV: big-endian 128-bit media sequence number.
pub fn iv_from_media_sequence(seq: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..16].copy_from_slice(&seq.to_be_bytes());
    iv
}

/// Parses an HLS `IV=0x...` hex literal (up to 32 hex digits, left-padded with zeros).
pub fn parse_hex_iv(raw: &str) -> Option<[u8; 16]> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))?;
    if hex.is_empty() || hex.len() > 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let padded = format!("{hex:0>32}");
    let mut iv = [0u8; 16];
    for (i, slot) in iv.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&padded[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(iv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};

    #[test]
    fn fips_197_appendix_c1_vector() {
        let key: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let pt: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let ct: [u8; 16] = [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4,
            0xc5, 0x5a,
        ];

        let cipher = Aes128::new((&key).into());
        let mut block = GenericArray::clone_from_slice(&pt);
        cipher.encrypt_block(&mut block);
        assert_eq!(block.as_slice(), &ct);

        cipher.decrypt_block(&mut block);
        assert_eq!(block.as_slice(), &pt);
    }

    #[test]
    fn nist_sp800_38a_f22_cbc_and_pkcs7() {
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let pt_block1: [u8; 16] = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let ct_block1: [u8; 16] = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];

        let mut dec_block = ct_block1;
        Aes128CbcDec::new((&key).into(), (&iv).into())
            .decrypt_block_mut(GenericArray::from_mut_slice(&mut dec_block));
        assert_eq!(dec_block, pt_block1);

        // Roundtrip empty, exact block boundary, and non-aligned payloads.
        for msg in [
            b"".as_slice(),
            b"0123456789abcdef".as_slice(),
            b"Hello HLS AES-128!".as_slice(),
        ] {
            let mut ct = encrypt_aes128_cbc(&key, &iv, msg);
            assert_eq!(decrypt_aes128_cbc(&key, &iv, &ct).expect("decrypt"), msg);
            decrypt_aes128_cbc_in_place(&key, &iv, &mut ct).expect("in-place");
            assert_eq!(ct, msg);
        }

        // Bad padding and unaligned ciphertext must fail cleanly.
        let mut ct = encrypt_aes128_cbc(&key, &iv, b"Hello HLS AES-128!");
        let last = ct.len() - 1;
        ct[last] ^= 0xff;
        assert!(decrypt_aes128_cbc(&key, &iv, &ct).is_err());
        assert!(decrypt_aes128_cbc(&key, &iv, &[0u8; 15]).is_err());
        assert!(decrypt_aes128_cbc(&key, &iv, &[]).is_err());
    }

    #[test]
    fn rfc8216_iv_helpers() {
        let iv = iv_from_media_sequence(0x0102_0304);
        assert_eq!(&iv[..12], &[0u8; 12]);
        assert_eq!(&iv[12..], &[0x01, 0x02, 0x03, 0x04]);

        let parsed = parse_hex_iv("0x00000000000000000000000001020304").expect("iv");
        assert_eq!(parsed, iv);
        assert!(parse_hex_iv("0xZZ").is_none());
        assert!(parse_hex_iv("1234").is_none());
    }
}
