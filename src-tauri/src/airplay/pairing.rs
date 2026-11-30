//! Legacy AirPlay pairing (pair-setup / pair-verify) using Ed25519 + X25519.
//!
//! Protocol as implemented by UxPlay/RPiPlay (`lib/pairing.c`):
//! * pair-setup: client sends its 32-byte Ed25519 key, we answer with ours.
//! * pair-verify #1: `[1,0,0,0] | client X25519 pub (32) | client Ed25519 pub (32)`.
//!   We answer `our X25519 pub (32) | AES-CTR(sign(our_pub | their_pub)) (64)`.
//! * pair-verify #2: `[0,0,0,0] | AES-CTR(client signature) (64)`; the CTR stream continues
//!   after the 64 bytes used for our signature.

use crate::airplay::crypto::{sha512_16, Aes128Ctr};
use ctr::cipher::{KeyIvInit, StreamCipher};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use x25519_dalek::{PublicKey, StaticSecret};

const SALT_KEY: &[u8] = b"Pair-Verify-AES-Key";
const SALT_IV: &[u8] = b"Pair-Verify-AES-IV";

#[derive(Debug)]
pub enum PairingError {
    Malformed,
    BadSignature,
}

impl std::error::Error for PairingError {}

impl std::fmt::Display for PairingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairingError::Malformed => write!(f, "malformed pairing message"),
            PairingError::BadSignature => write!(f, "pairing signature verification failed"),
        }
    }
}

pub struct PairVerify {
    our_public: [u8; 32],
    their_public: [u8; 32],
    their_ed: [u8; 32],
    shared_secret: [u8; 32],
    verified: bool,
}

impl PairVerify {
    pub fn shared_secret(&self) -> Option<&[u8; 32]> {
        self.verified.then_some(&self.shared_secret)
    }

    fn cipher(&self) -> Aes128Ctr {
        let key = sha512_16(&[SALT_KEY, &self.shared_secret]);
        let iv = sha512_16(&[SALT_IV, &self.shared_secret]);
        Aes128Ctr::new(&key.into(), &iv.into())
    }
}

/// Handles pair-verify step 1; returns the state and the 96-byte response body.
pub fn verify_step1(
    signing_key: &SigningKey,
    body: &[u8],
) -> Result<(PairVerify, Vec<u8>), PairingError> {
    if body.len() < 68 || body[0] != 1 {
        return Err(PairingError::Malformed);
    }
    let their_public: [u8; 32] = body[4..36].try_into().unwrap();
    let their_ed: [u8; 32] = body[36..68].try_into().unwrap();

    let secret = StaticSecret::from(rand::random::<[u8; 32]>());
    let our_public = PublicKey::from(&secret).to_bytes();
    let shared_secret = *secret
        .diffie_hellman(&PublicKey::from(their_public))
        .as_bytes();

    let pv = PairVerify {
        our_public,
        their_public,
        their_ed,
        shared_secret,
        verified: false,
    };

    let mut msg = [0u8; 64];
    msg[..32].copy_from_slice(&our_public);
    msg[32..].copy_from_slice(&their_public);
    let mut signature = signing_key.sign(&msg).to_bytes();
    pv.cipher().apply_keystream(&mut signature);

    let mut response = Vec::with_capacity(96);
    response.extend_from_slice(&our_public);
    response.extend_from_slice(&signature);
    Ok((pv, response))
}

/// Handles pair-verify step 2 (client proves possession of its Ed25519 key).
pub fn verify_step2(pv: &mut PairVerify, body: &[u8]) -> Result<(), PairingError> {
    if body.len() < 68 {
        return Err(PairingError::Malformed);
    }
    let mut cipher = pv.cipher();
    // Skip the keystream used for our own signature in step 1.
    let mut skip = [0u8; 64];
    cipher.apply_keystream(&mut skip);

    let mut sig = [0u8; 64];
    sig.copy_from_slice(&body[4..68]);
    cipher.apply_keystream(&mut sig);

    let mut msg = [0u8; 64];
    msg[..32].copy_from_slice(&pv.their_public);
    msg[32..].copy_from_slice(&pv.our_public);

    let key = VerifyingKey::from_bytes(&pv.their_ed).map_err(|_| PairingError::BadSignature)?;
    key.verify(&msg, &Signature::from_bytes(&sig))
        .map_err(|_| PairingError::BadSignature)?;
    pv.verified = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulates an Apple client performing pair-verify against our implementation.
    #[test]
    fn full_pair_verify_roundtrip() {
        let server_key = SigningKey::from_bytes(&rand::random());
        let client_key = SigningKey::from_bytes(&rand::random());
        let client_secret = StaticSecret::from(rand::random::<[u8; 32]>());
        let client_public = PublicKey::from(&client_secret).to_bytes();

        let mut step1 = vec![1, 0, 0, 0];
        step1.extend_from_slice(&client_public);
        step1.extend_from_slice(&client_key.verifying_key().to_bytes());

        let (mut pv, resp) = verify_step1(&server_key, &step1).unwrap();
        assert_eq!(resp.len(), 96);
        let server_public: [u8; 32] = resp[..32].try_into().unwrap();

        // Client derives the same secret and checks our signature.
        let shared = *client_secret
            .diffie_hellman(&PublicKey::from(server_public))
            .as_bytes();
        let key = sha512_16(&[SALT_KEY, &shared]);
        let iv = sha512_16(&[SALT_IV, &shared]);
        let mut cipher = Aes128Ctr::new(&key.into(), &iv.into());
        let mut server_sig: [u8; 64] = resp[32..].try_into().unwrap();
        cipher.apply_keystream(&mut server_sig);
        let mut msg = [0u8; 64];
        msg[..32].copy_from_slice(&server_public);
        msg[32..].copy_from_slice(&client_public);
        server_key
            .verifying_key()
            .verify(&msg, &Signature::from_bytes(&server_sig))
            .expect("server signature valid");

        // Client signs and encrypts with the continuing CTR stream.
        let mut cmsg = [0u8; 64];
        cmsg[..32].copy_from_slice(&client_public);
        cmsg[32..].copy_from_slice(&server_public);
        let mut csig = client_key.sign(&cmsg).to_bytes();
        cipher.apply_keystream(&mut csig);
        let mut step2 = vec![0, 0, 0, 0];
        step2.extend_from_slice(&csig);

        assert!(pv.shared_secret().is_none());
        verify_step2(&mut pv, &step2).unwrap();
        assert_eq!(pv.shared_secret(), Some(&shared));
    }

    #[test]
    fn rejects_tampered_signature() {
        let server_key = SigningKey::from_bytes(&rand::random());
        let client_key = SigningKey::from_bytes(&rand::random());
        let client_public =
            PublicKey::from(&StaticSecret::from(rand::random::<[u8; 32]>())).to_bytes();
        let mut step1 = vec![1, 0, 0, 0];
        step1.extend_from_slice(&client_public);
        step1.extend_from_slice(&client_key.verifying_key().to_bytes());
        let (mut pv, _) = verify_step1(&server_key, &step1).unwrap();
        let step2 = [0u8; 68];
        assert!(verify_step2(&mut pv, &step2).is_err());
        assert!(pv.shared_secret().is_none());
    }

    #[test]
    fn rejects_short_messages() {
        let server_key = SigningKey::from_bytes(&rand::random());
        assert!(verify_step1(&server_key, &[1, 0, 0]).is_err());
    }
}
