//! Key derivation helpers for AirPlay mirroring.

use ctr::cipher::KeyIvInit;
use sha2::{Digest, Sha512};

/// AES-128 in CTR mode with a 128-bit big-endian counter (matches OpenSSL's CTR mode).
pub type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;

/// First 16 bytes of SHA-512 over the concatenation of `parts`.
pub fn sha512_16(parts: &[&[u8]]) -> [u8; 16] {
    let mut hasher = Sha512::new();
    for p in parts {
        hasher.update(p);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// The FairPlay-decrypted AES key is hashed with the pair-verify ECDH secret when pairing
/// took place (all modern Apple clients do this).
pub fn session_key(fairplay_key: &[u8; 16], ecdh_secret: Option<&[u8; 32]>) -> [u8; 16] {
    match ecdh_secret {
        Some(secret) => sha512_16(&[fairplay_key, secret]),
        None => *fairplay_key,
    }
}

/// Creates the continuous AES-CTR cipher used for one mirroring video stream.
pub fn mirror_cipher(session_key: &[u8; 16], stream_connection_id: u64) -> Aes128Ctr {
    let (key, iv) = mirror_key_iv(session_key, stream_connection_id);
    Aes128Ctr::new(&key.into(), &iv.into())
}

pub fn mirror_key_iv(session_key: &[u8; 16], stream_connection_id: u64) -> ([u8; 16], [u8; 16]) {
    let key_salt = format!("AirPlayStreamKey{stream_connection_id}");
    let iv_salt = format!("AirPlayStreamIV{stream_connection_id}");
    (
        sha512_16(&[key_salt.as_bytes(), session_key]),
        sha512_16(&[iv_salt.as_bytes(), session_key]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ctr::cipher::StreamCipher;

    #[test]
    fn session_key_without_pairing_is_identity() {
        let k = [7u8; 16];
        assert_eq!(session_key(&k, None), k);
        assert_ne!(session_key(&k, Some(&[1u8; 32])), k);
    }

    #[test]
    fn mirror_key_uses_decimal_connection_id() {
        let k = [3u8; 16];
        let (key, iv) = mirror_key_iv(&k, 12345);
        assert_eq!(key, sha512_16(&[b"AirPlayStreamKey12345", &k]));
        assert_eq!(iv, sha512_16(&[b"AirPlayStreamIV12345", &k]));
    }

    /// The mirroring stream is one continuous CTR keystream across packets of arbitrary
    /// length (UxPlay carries partial-block state between packets).
    #[test]
    fn ctr_stream_is_continuous_across_packets() {
        let k = [9u8; 16];
        let plain: Vec<u8> = (0..1000u32).map(|i| (i * 31 % 251) as u8).collect();

        let mut whole = plain.clone();
        mirror_cipher(&k, 42).apply_keystream(&mut whole);

        let mut pieces = plain.clone();
        let mut c = mirror_cipher(&k, 42);
        let mut off = 0;
        for len in [5usize, 16, 33, 1, 400, 545] {
            c.apply_keystream(&mut pieces[off..off + len]);
            off += len;
        }
        assert_eq!(off, plain.len());
        assert_eq!(whole, pieces);
    }
}
