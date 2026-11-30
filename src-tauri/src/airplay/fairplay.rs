//! FairPlay v3 handshake (fp-setup) and AES key decryption via the vendored playfair code.

use std::sync::Mutex;

mod replies {
    include!("../../vendor/fairplay_replies.rs");
}

extern "C" {
    fn playfair_decrypt(message3: *mut u8, cipher_text: *mut u8, key_out: *mut u8);
}

/// playfair keeps no per-call state we rely on, but it was never audited for thread safety.
static PLAYFAIR_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, PartialEq, Eq)]
pub enum FairPlayError {
    UnsupportedVersion,
    BadLength,
}

impl std::fmt::Display for FairPlayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FairPlayError::UnsupportedVersion => write!(f, "unsupported FairPlay version"),
            FairPlayError::BadLength => write!(f, "unexpected FairPlay message length"),
        }
    }
}

impl std::error::Error for FairPlayError {}

/// fp-setup phase 1: 16-byte request, 142-byte canned reply chosen by the mode byte.
pub fn setup(request: &[u8]) -> Result<Vec<u8>, FairPlayError> {
    if request.len() != 16 {
        return Err(FairPlayError::BadLength);
    }
    let mode = request[14] as usize;
    if request[4] != 0x03 || mode >= 4 {
        return Err(FairPlayError::UnsupportedVersion);
    }
    Ok(replies::REPLY_MESSAGES[mode].to_vec())
}

/// fp-setup phase 2: 164-byte request. Returns the key message to keep and the 32-byte reply.
pub fn handshake(request: &[u8]) -> Result<([u8; 164], Vec<u8>), FairPlayError> {
    if request.len() != 164 {
        return Err(FairPlayError::BadLength);
    }
    // Byte 12 is the key mode; playfair indexes its tables with it, so it must be < 4.
    if request[4] != 0x03 || request[12] >= 4 {
        return Err(FairPlayError::UnsupportedVersion);
    }
    let mut keymsg = [0u8; 164];
    keymsg.copy_from_slice(request);
    let mut reply = Vec::with_capacity(32);
    reply.extend_from_slice(&replies::FP_HEADER);
    reply.extend_from_slice(&request[144..164]);
    Ok((keymsg, reply))
}

/// Decrypts the 72-byte `ekey` from SETUP into the 16-byte AES session key.
pub fn decrypt_key(keymsg: &[u8; 164], ekey: &[u8]) -> Result<[u8; 16], FairPlayError> {
    if ekey.len() != 72 {
        return Err(FairPlayError::BadLength);
    }
    if keymsg[12] >= 4 {
        return Err(FairPlayError::UnsupportedVersion);
    }
    let mut message = *keymsg;
    let mut cipher = [0u8; 72];
    cipher.copy_from_slice(ekey);
    let mut out = [0u8; 16];
    let _guard = PLAYFAIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: buffers have the sizes playfair expects (164, 72, 16 bytes) and are exclusively
    // owned for the duration of the call.
    unsafe { playfair_decrypt(message.as_mut_ptr(), cipher.as_mut_ptr(), out.as_mut_ptr()) };
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_returns_reply_for_mode() {
        let mut req = [0u8; 16];
        req[4] = 0x03;
        req[14] = 2;
        let reply = setup(&req).unwrap();
        assert_eq!(reply.len(), 142);
        assert_eq!(&reply[..4], b"FPLY");
        assert_eq!(reply[13], 2);
    }

    #[test]
    fn setup_rejects_v2_and_bad_mode() {
        let mut req = [0u8; 16];
        req[4] = 0x02;
        assert_eq!(setup(&req), Err(FairPlayError::UnsupportedVersion));
        req[4] = 0x03;
        req[14] = 9;
        assert_eq!(setup(&req), Err(FairPlayError::UnsupportedVersion));
    }

    #[test]
    fn handshake_echoes_tail() {
        let mut req = [0u8; 164];
        req[4] = 0x03;
        for (i, b) in req[144..].iter_mut().enumerate() {
            *b = i as u8;
        }
        let (keymsg, reply) = handshake(&req).unwrap();
        assert_eq!(keymsg, req);
        assert_eq!(reply.len(), 32);
        assert_eq!(&reply[..12], &replies::FP_HEADER);
        assert_eq!(&reply[12..], &req[144..]);
    }

    #[test]
    fn decrypt_is_deterministic() {
        let mut keymsg = [0x5au8; 164];
        keymsg[4] = 0x03;
        keymsg[12] = 1;
        let ekey = [0xa5u8; 72];
        let a = decrypt_key(&keymsg, &ekey).unwrap();
        let b = decrypt_key(&keymsg, &ekey).unwrap();
        assert_eq!(a, b);
        assert!(decrypt_key(&keymsg, &ekey[..10]).is_err());
        keymsg[12] = 0x5a;
        assert_eq!(
            decrypt_key(&keymsg, &ekey),
            Err(FairPlayError::UnsupportedVersion)
        );
    }
}
