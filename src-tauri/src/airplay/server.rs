//! AirPlay control connection (RTSP on TCP port 7000): pairing, FairPlay, SETUP/TEARDOWN.

use crate::airplay::crypto;
use crate::airplay::rtsp::{self, Request, Response};
use crate::airplay::session::Sessions;
use crate::airplay::sync::SyncClock;
use crate::airplay::{
    audio, auth, fairplay, info, mirror, ntp, pairing, Access, AudioSink, Event, EventSink,
    ReceiverConfig,
};
use plist::{Dictionary, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio_util::sync::CancellationToken;

/// How long an on-screen code stays valid without being used.
const CODE_LIFETIME: Duration = Duration::from_secs(300);
const MAX_AUTH_FAILURES: u32 = 5;

#[derive(Default)]
struct AuthState {
    nonce: Option<String>,
    code: Option<(String, Instant)>,
    failures: u32,
}

pub struct Shared {
    pub cfg: ReceiverConfig,
    pub sink: Arc<dyn EventSink>,
    pub sessions: Sessions,
    auth: Mutex<AuthState>,
}

impl Shared {
    pub fn new(cfg: ReceiverConfig, sink: Arc<dyn EventSink>) -> Self {
        Self {
            cfg,
            sink,
            sessions: Sessions::default(),
            auth: Mutex::new(AuthState::default()),
        }
    }
}

pub async fn accept_loop(listener: TcpListener, shared: Arc<Shared>, cancel: CancellationToken) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            r = listener.accept() => match r {
                Ok((stream, peer)) => {
                    log::debug!("control connection from {peer}");
                    tokio::spawn(handle_connection(stream, peer, shared.clone(), cancel.child_token()));
                }
                Err(e) => {
                    log::warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }
}

struct AudioStream {
    sink: Arc<dyn AudioSink>,
    cancel: CancellationToken,
}

struct StreamSession {
    id: u64,
    cancel: CancellationToken,
    /// AES IV for audio (`eiv` from the first SETUP).
    audio_iv: [u8; 16],
    volume: Arc<audio::Volume>,
    clock: Arc<SyncClock>,
    audio: Option<AudioStream>,
}

impl StreamSession {
    fn stop_audio(&mut self) {
        if let Some(a) = self.audio.take() {
            a.cancel.cancel();
        }
    }
}

struct Conn {
    peer: SocketAddr,
    shared: Arc<Shared>,
    pair: Option<pairing::PairVerify>,
    fp_keymsg: Option<[u8; 164]>,
    session_key: Option<[u8; 16]>,
    authenticated: bool,
    stream: Option<StreamSession>,
}

async fn handle_connection(
    stream: TcpStream,
    peer: SocketAddr,
    shared: Arc<Shared>,
    cancel: CancellationToken,
) {
    let _ = stream.set_nodelay(true);
    let (rd, mut wr) = stream.into_split();
    let mut rd = BufReader::new(rd);
    let mut conn = Conn {
        peer,
        shared,
        pair: None,
        fp_keymsg: None,
        session_key: None,
        authenticated: false,
        stream: None,
    };

    loop {
        let session_token = conn.stream.as_ref().map(|s| s.cancel.clone());
        let session_cancelled = async move {
            match session_token {
                Some(t) => t.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let req = tokio::select! {
            _ = cancel.cancelled() => break,
            _ = session_cancelled => {
                log::info!("{peer}: session ended by receiver (takeover or disconnect)");
                break;
            }
            r = rtsp::read_request(&mut rd) => match r {
                Ok(Some(req)) => req,
                Ok(None) => break,
                Err(e) => {
                    log::debug!("{peer}: read error: {e}");
                    break;
                }
            }
        };

        log::debug!("{peer}: {} {}", req.method, req.uri);
        let resp = conn.handle(&req).await;
        let bytes = resp.serialize(&req.version, req.header("CSeq"));
        if let Err(e) = wr.write_all(&bytes).await {
            log::debug!("{peer}: write error: {e}");
            break;
        }
        if resp.close {
            break;
        }
    }
    conn.end_stream();
    log::debug!("{peer}: control connection closed");
}

impl Conn {
    async fn handle(&mut self, req: &Request) -> Response {
        let path = req.uri.split('?').next().unwrap_or("");
        match (req.method.as_str(), path) {
            ("OPTIONS", _) => Response::ok().header(
                "Public",
                "SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER, POST, GET",
            ),
            ("GET", "/info") => Response::ok().plist(&info::info_plist(&self.shared.cfg)),
            ("POST", "/pair-setup") => Response::ok().body(
                "application/octet-stream",
                self.shared.cfg.public_key().to_vec(),
            ),
            ("POST", "/pair-verify") => self.pair_verify(req),
            ("POST", "/fp-setup") => self.fp_setup(req),
            ("SETUP", _) => self.setup(req).await,
            ("GET_PARAMETER", _) => {
                if String::from_utf8_lossy(&req.body).contains("volume") {
                    Response::ok().body("text/parameters", b"volume: 0.000000\r\n".to_vec())
                } else {
                    Response::ok()
                }
            }
            ("RECORD", _) => Response::ok()
                .header("Audio-Latency", "11025")
                .header("Audio-Jack-Status", "connected; type=analog"),
            ("TEARDOWN", _) => self.teardown(req),
            ("SET_PARAMETER", _) => {
                if let (Some(db), Some(s)) = (audio::parse_volume(&req.body), &self.stream) {
                    log::debug!("{}: volume {db} dB", self.peer);
                    s.volume.set_db(db);
                }
                Response::ok()
            }
            ("FLUSH", _) => {
                if let Some(a) = self.stream.as_ref().and_then(|s| s.audio.as_ref()) {
                    a.sink.flush();
                }
                Response::ok()
            }
            ("PAUSE", _) | ("POST", _) => Response::ok(),
            _ => {
                log::debug!("unhandled request {} {}", req.method, req.uri);
                Response::new(404, "Not Found")
            }
        }
    }

    fn pair_verify(&mut self, req: &Request) -> Response {
        let body = &req.body;
        if body.first() == Some(&1) {
            match pairing::verify_step1(&self.shared.cfg.signing_key, body) {
                Ok((pv, resp)) => {
                    self.pair = Some(pv);
                    Response::ok().body("application/octet-stream", resp)
                }
                Err(e) => {
                    log::warn!("{}: pair-verify 1 failed: {e}", self.peer);
                    Response::bad_request()
                }
            }
        } else {
            let Some(pv) = self.pair.as_mut() else {
                return Response::bad_request();
            };
            match pairing::verify_step2(pv, body) {
                Ok(()) => Response::ok().body("application/octet-stream", Vec::new()),
                Err(e) => {
                    log::warn!("{}: pair-verify 2 failed: {e}", self.peer);
                    self.pair = None;
                    Response::new(403, "Forbidden").close()
                }
            }
        }
    }

    fn fp_setup(&mut self, req: &Request) -> Response {
        let result = match req.body.len() {
            16 => fairplay::setup(&req.body),
            164 => fairplay::handshake(&req.body).map(|(keymsg, reply)| {
                self.fp_keymsg = Some(keymsg);
                reply
            }),
            _ => Err(fairplay::FairPlayError::BadLength),
        };
        match result {
            Ok(reply) => Response::ok().body("application/octet-stream", reply),
            Err(e) => {
                log::warn!("{}: fp-setup failed: {e}", self.peer);
                Response::bad_request()
            }
        }
    }

    /// Digest authentication, checked on the first SETUP (same as UxPlay).
    fn authorize(&mut self, req: &Request) -> Option<Response> {
        if self.authenticated {
            return None;
        }
        let shared = self.shared.clone();
        let mut st = shared.auth.lock().unwrap_or_else(|e| e.into_inner());
        let password = match &shared.cfg.access {
            Access::Open => return None,
            Access::Password(p) => p.clone(),
            Access::OnscreenCode => {
                let expired = st
                    .code
                    .as_ref()
                    .is_none_or(|(_, at)| at.elapsed() > CODE_LIFETIME);
                if expired || st.failures >= MAX_AUTH_FAILURES {
                    st.code = Some((auth::new_code(), Instant::now()));
                    st.failures = 0;
                }
                let code = st.code.as_ref().map(|(c, _)| c.clone()).unwrap_or_default();
                if req.header("Authorization").is_none() {
                    shared
                        .sink
                        .emit(Event::ShowAccessCode { code: code.clone() });
                }
                code
            }
        };

        if let Some(header) = req.header("Authorization") {
            if auth::verify(&req.method, header, &password, st.nonce.as_deref()) {
                log::info!("{}: client authenticated", self.peer);
                self.authenticated = true;
                st.nonce = None;
                st.failures = 0;
                if shared.cfg.access == Access::OnscreenCode {
                    st.code = None;
                    shared.sink.emit(Event::HideAccessCode);
                }
                return None;
            }
            st.failures += 1;
            log::info!("{}: authentication failed", self.peer);
        }

        let nonce = auth::new_nonce();
        st.nonce = Some(nonce.clone());
        Some(Response::new(401, "Unauthorized").header("WWW-Authenticate", auth::challenge(&nonce)))
    }

    async fn setup(&mut self, req: &Request) -> Response {
        let root = match plist::from_bytes::<Value>(&req.body) {
            Ok(Value::Dictionary(d)) => d,
            _ => {
                log::warn!("{}: SETUP without plist body", self.peer);
                return Response::bad_request();
            }
        };
        let mut res = Dictionary::new();

        let ekey = root.get("ekey").and_then(Value::as_data);
        let eiv = root.get("eiv").and_then(Value::as_data);
        if let (Some(ekey), Some(eiv)) = (ekey, eiv) {
            if let Some(challenge) = self.authorize(req) {
                return challenge;
            }
            let mut audio_iv = [0u8; 16];
            if eiv.len() == 16 {
                audio_iv.copy_from_slice(eiv);
            }
            match self.start_session(req, &root, ekey, audio_iv).await {
                Ok(timing_port) => {
                    res.insert("eventPort".into(), Value::Integer(0u64.into()));
                    res.insert(
                        "timingPort".into(),
                        Value::Integer((timing_port as u64).into()),
                    );
                }
                Err(e) => {
                    log::error!("{}: session setup failed: {e:#}", self.peer);
                    return Response::bad_request().close();
                }
            }
        }

        if let Some(streams) = root.get("streams").and_then(Value::as_array) {
            let mut out = Vec::new();
            for s in streams {
                let Some(s) = s.as_dictionary() else { continue };
                match self.setup_stream(s).await {
                    Ok(Some(d)) => out.push(Value::Dictionary(d)),
                    Ok(None) => {}
                    Err(e) => {
                        log::error!("{}: stream setup failed: {e:#}", self.peer);
                        return Response::bad_request().close();
                    }
                }
            }
            res.insert("streams".into(), Value::Array(out));
        }

        Response::ok().plist(&Value::Dictionary(res))
    }

    async fn start_session(
        &mut self,
        req: &Request,
        root: &Dictionary,
        ekey: &[u8],
        audio_iv: [u8; 16],
    ) -> anyhow::Result<u16> {
        let keymsg = self
            .fp_keymsg
            .ok_or_else(|| anyhow::anyhow!("SETUP before FairPlay handshake"))?;
        let aes_key = fairplay::decrypt_key(&keymsg, ekey)?;
        let ecdh = self.pair.as_ref().and_then(|p| p.shared_secret());
        self.session_key = Some(crypto::session_key(&aes_key, ecdh));

        self.end_stream();
        let shared = &self.shared;
        let id = shared.sessions.next_id();
        let cancel = CancellationToken::new();
        shared.sessions.activate(id, cancel.clone());

        let clock = Arc::new(SyncClock::new());
        let timing = UdpSocket::bind(("0.0.0.0", 0)).await?;
        let timing_port = timing.local_addr()?.port();
        let remote_timing = uint_value(root.get("timingPort")).unwrap_or(0) as u16;
        if remote_timing != 0 {
            let remote = SocketAddr::new(self.peer.ip(), remote_timing);
            tokio::spawn(ntp::run(
                timing,
                remote,
                clock.clone(),
                cancel.child_token(),
            ));
        }

        let client = root
            .get("name")
            .and_then(Value::as_string)
            .map(str::to_string)
            .or_else(|| req.header("X-Apple-Client-Name").map(str::to_string))
            .or_else(|| {
                root.get("model")
                    .and_then(Value::as_string)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| self.peer.ip().to_string());
        log::info!("{}: mirroring session {id} started ({client})", self.peer);

        self.stream = Some(StreamSession {
            id,
            cancel,
            audio_iv,
            volume: Arc::new(audio::Volume::default()),
            clock,
            audio: None,
        });
        shared.sink.emit(Event::SessionStarted {
            session: id,
            client,
        });
        Ok(timing_port)
    }

    async fn setup_stream(&mut self, s: &Dictionary) -> anyhow::Result<Option<Dictionary>> {
        let shared = self.shared.clone();
        let (Some(session), Some(key)) = (self.stream.as_mut(), self.session_key) else {
            anyhow::bail!("stream SETUP before session SETUP");
        };
        let kind = uint_value(s.get("type")).unwrap_or(0);
        let mut res = Dictionary::new();
        match kind {
            110 => {
                let scid = uint_value(s.get("streamConnectionID")).unwrap_or(0);
                let listener = TcpListener::bind(("0.0.0.0", 0)).await?;
                let port = listener.local_addr()?.port();
                tokio::spawn(mirror::run(
                    listener,
                    crypto::mirror_cipher(&key, scid),
                    session.id,
                    shared.sink.clone(),
                    session.clock.clone(),
                    session.cancel.child_token(),
                ));
                res.insert("type".into(), Value::Integer(110u64.into()));
                res.insert("dataPort".into(), Value::Integer((port as u64).into()));
            }
            96 => {
                // Mirroring audio: AAC-ELD (ct=8), sometimes AAC-LC (ct=4).
                let data = UdpSocket::bind(("0.0.0.0", 0)).await?;
                let control = UdpSocket::bind(("0.0.0.0", 0)).await?;
                let data_port = data.local_addr()?.port();
                let control_port = control.local_addr()?.port();
                let params = audio::AudioParams {
                    compression: uint_value(s.get("ct")).unwrap_or(audio::CT_AAC_ELD),
                    key,
                    iv: session.audio_iv,
                };

                session.stop_audio();
                let cancel = session.cancel.child_token();
                let opener = shared.sink.clone();
                let output = tokio::task::spawn_blocking(move || opener.open_audio())
                    .await
                    .ok()
                    .flatten();
                match output {
                    Some(sink) => {
                        tokio::spawn(audio::run(
                            data,
                            control,
                            params,
                            sink.clone(),
                            session.volume.clone(),
                            session.clock.clone(),
                            cancel.clone(),
                        ));
                        session.audio = Some(AudioStream { sink, cancel });
                    }
                    None => {
                        tokio::spawn(ntp::drain(data, cancel.clone()));
                        tokio::spawn(ntp::drain(control, cancel));
                    }
                }
                res.insert("type".into(), Value::Integer(96u64.into()));
                res.insert("dataPort".into(), Value::Integer((data_port as u64).into()));
                res.insert(
                    "controlPort".into(),
                    Value::Integer((control_port as u64).into()),
                );
            }
            other => {
                log::debug!("ignoring stream type {other}");
                return Ok(None);
            }
        }
        Ok(Some(res))
    }

    fn teardown(&mut self, req: &Request) -> Response {
        let streams: Vec<u64> = plist::from_bytes::<Value>(&req.body)
            .ok()
            .and_then(|v| {
                v.as_dictionary()
                    .and_then(|d| d.get("streams"))
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| uint_value(s.as_dictionary()?.get("type")))
                            .collect()
                    })
            })
            .unwrap_or_default();
        // Audio-only teardown keeps the video session; anything else ends it.
        if streams.is_empty() || streams.contains(&110) {
            self.end_stream();
        } else if streams.contains(&96) {
            if let Some(s) = self.stream.as_mut() {
                s.stop_audio();
            }
        }
        Response::ok()
    }

    fn end_stream(&mut self) {
        if let Some(s) = self.stream.take() {
            s.cancel.cancel();
            self.shared.sessions.release(s.id);
            log::info!("{}: session {} ended", self.peer, s.id);
            self.shared.sink.emit(Event::SessionEnded { session: s.id });
        }
    }
}

/// Reads an integer that may be encoded signed (e.g. negative streamConnectionID) as u64.
fn uint_value(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    v.as_unsigned_integer()
        .or_else(|| v.as_signed_integer().map(|i| i as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::airplay::tests::test_config;
    use ctr::cipher::StreamCipher;
    use ed25519_dalek::{Signer, SigningKey};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use x25519_dalek::{PublicKey, StaticSecret};

    #[derive(Default)]
    struct TestAudio {
        samples: Mutex<Vec<f32>>,
        flushed: std::sync::atomic::AtomicBool,
    }
    impl AudioSink for TestAudio {
        fn sample_rate(&self) -> u32 {
            44_100
        }
        fn push(&self, stereo: &[f32], _play_at: Option<std::time::Instant>) {
            self.samples.lock().unwrap().extend_from_slice(stereo);
        }
        fn flush(&self) {
            self.flushed
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        fn take_flush(&self) -> bool {
            self.flushed
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        }
    }

    #[derive(Default)]
    struct Collect(Mutex<Vec<Event>>, Arc<TestAudio>);
    impl EventSink for Collect {
        fn emit(&self, e: Event) {
            self.0.lock().unwrap().push(e);
        }
        fn open_audio(&self) -> Option<Arc<dyn AudioSink>> {
            Some(self.1.clone())
        }
    }

    struct Client {
        stream: BufReader<TcpStream>,
        cseq: u32,
    }

    impl Client {
        async fn request(
            &mut self,
            method: &str,
            uri: &str,
            extra: &[(&str, &str)],
            body: &[u8],
        ) -> (u16, Vec<(String, String)>, Vec<u8>) {
            self.cseq += 1;
            let mut s = format!(
                "{method} {uri} RTSP/1.0\r\nCSeq: {}\r\nContent-Length: {}\r\n",
                self.cseq,
                body.len()
            );
            for (k, v) in extra {
                s.push_str(&format!("{k}: {v}\r\n"));
            }
            s.push_str("\r\n");
            let w = self.stream.get_mut();
            w.write_all(s.as_bytes()).await.unwrap();
            w.write_all(body).await.unwrap();
            // Responses have the same framing as requests; reuse the parser.
            let resp = rtsp::read_request(&mut self.stream).await.unwrap().unwrap();
            let status = resp.uri.parse().unwrap();
            (status, resp.headers, resp.body)
        }
    }

    fn bplist(v: Value) -> Vec<u8> {
        let mut buf = Vec::new();
        plist::to_writer_binary(&mut buf, &v).unwrap();
        buf
    }

    fn dict(entries: Vec<(&str, Value)>) -> Value {
        let mut d = Dictionary::new();
        for (k, v) in entries {
            d.insert(k.into(), v);
        }
        Value::Dictionary(d)
    }

    async fn start(
        cfg: ReceiverConfig,
    ) -> (Arc<Collect>, Arc<Shared>, SocketAddr, CancellationToken) {
        let sink = Arc::new(Collect::default());
        let shared = Arc::new(Shared::new(cfg, sink.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        tokio::spawn(accept_loop(listener, shared.clone(), cancel.clone()));
        (sink, shared, addr, cancel)
    }

    async fn connect(addr: SocketAddr) -> Client {
        Client {
            stream: BufReader::new(TcpStream::connect(addr).await.unwrap()),
            cseq: 0,
        }
    }

    /// Performs pairing + FairPlay like an iOS device. Returns the session key the receiver
    /// should derive for the given `ekey`.
    async fn handshake(c: &mut Client, ekey: &[u8; 72]) -> [u8; 16] {
        let (st, _, body) = c.request("GET", "/info", &[], &[]).await;
        assert_eq!(st, 200);
        assert!(body.starts_with(b"bplist00"));

        let client_ed = SigningKey::from_bytes(&[9u8; 32]);
        let (st, _, server_ed) = c
            .request(
                "POST",
                "/pair-setup",
                &[],
                &client_ed.verifying_key().to_bytes(),
            )
            .await;
        assert_eq!((st, server_ed.len()), (200, 32));

        let secret = StaticSecret::from([4u8; 32]);
        let public = PublicKey::from(&secret).to_bytes();
        let mut m1 = vec![1, 0, 0, 0];
        m1.extend_from_slice(&public);
        m1.extend_from_slice(&client_ed.verifying_key().to_bytes());
        let (st, _, r1) = c.request("POST", "/pair-verify", &[], &m1).await;
        assert_eq!((st, r1.len()), (200, 96));
        let server_pub: [u8; 32] = r1[..32].try_into().unwrap();
        let shared = *secret
            .diffie_hellman(&PublicKey::from(server_pub))
            .as_bytes();
        let k = crypto::sha512_16(&[b"Pair-Verify-AES-Key", &shared]);
        let iv = crypto::sha512_16(&[b"Pair-Verify-AES-IV", &shared]);
        let mut cipher = <crypto::Aes128Ctr as ctr::cipher::KeyIvInit>::new(&k.into(), &iv.into());
        let mut skip = [0u8; 64];
        cipher.apply_keystream(&mut skip);
        let mut msg = [0u8; 64];
        msg[..32].copy_from_slice(&public);
        msg[32..].copy_from_slice(&server_pub);
        let mut sig = client_ed.sign(&msg).to_bytes();
        cipher.apply_keystream(&mut sig);
        let mut m2 = vec![0, 0, 0, 0];
        m2.extend_from_slice(&sig);
        let (st, _, _) = c.request("POST", "/pair-verify", &[], &m2).await;
        assert_eq!(st, 200);

        let mut fp1 = [0u8; 16];
        fp1[4] = 3;
        fp1[14] = 1;
        let (st, _, r) = c.request("POST", "/fp-setup", &[], &fp1).await;
        assert_eq!((st, r.len()), (200, 142));
        let mut fp2 = [0u8; 164];
        fp2[4] = 3;
        fp2[100] = 0x42;
        let (st, _, r) = c.request("POST", "/fp-setup", &[], &fp2).await;
        assert_eq!((st, r.len()), (200, 32));

        let aes = fairplay::decrypt_key(&fp2, ekey).unwrap();
        crypto::session_key(&aes, Some(&shared))
    }

    fn setup1(ekey: &[u8; 72]) -> Vec<u8> {
        bplist(dict(vec![
            ("ekey", Value::Data(ekey.to_vec())),
            ("eiv", Value::Data(vec![0u8; 16])),
            ("timingProtocol", Value::String("NTP".into())),
            ("timingPort", Value::Integer(0u64.into())),
            ("name", Value::String("Test iPhone".into())),
        ]))
    }

    fn setup_video(scid: i64) -> Vec<u8> {
        bplist(dict(vec![(
            "streams",
            Value::Array(vec![dict(vec![
                ("type", Value::Integer(110u64.into())),
                ("streamConnectionID", Value::Integer(scid.into())),
            ])]),
        )]))
    }

    fn data_port(body: &[u8]) -> u16 {
        let v: Value = plist::from_bytes(body).unwrap();
        let s = &v
            .as_dictionary()
            .unwrap()
            .get("streams")
            .unwrap()
            .as_array()
            .unwrap()[0];
        s.as_dictionary()
            .unwrap()
            .get("dataPort")
            .unwrap()
            .as_unsigned_integer()
            .unwrap() as u16
    }

    #[tokio::test]
    async fn end_to_end_mirroring_session() {
        let (sink, _shared, addr, cancel) = start(test_config()).await;
        let mut c = connect(addr).await;
        let ekey = [0x33u8; 72];
        let key = handshake(&mut c, &ekey).await;

        let (st, _, body) = c
            .request("SETUP", "rtsp://127.0.0.1/1", &[], &setup1(&ekey))
            .await;
        assert_eq!(st, 200);
        let v: Value = plist::from_bytes(&body).unwrap();
        assert!(v.as_dictionary().unwrap().get("timingPort").is_some());

        let scid: i64 = -1234567890123;
        let (st, _, body) = c
            .request("SETUP", "rtsp://127.0.0.1/1", &[], &setup_video(scid))
            .await;
        assert_eq!(st, 200);
        let port = data_port(&body);

        // Send codec packet + encrypted IDR frame on the data port.
        let mut data = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let avcc = vec![
            1, 0x64, 0, 0x28, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 0x28, 1, 0, 2, 0x68, 0xee,
        ];
        let mut h = [0u8; 128];
        h[0..4].copy_from_slice(&(avcc.len() as u32).to_le_bytes());
        h[4] = 1;
        h[6] = 0x16;
        h[56..60].copy_from_slice(&888f32.to_le_bytes());
        h[60..64].copy_from_slice(&1920f32.to_le_bytes());
        data.write_all(&h).await.unwrap();
        data.write_all(&avcc).await.unwrap();

        let frame = vec![0, 0, 0, 5, 0x65, 1, 2, 3, 4];
        let mut enc = frame.clone();
        crypto::mirror_cipher(&key, scid as u64).apply_keystream(&mut enc);
        let mut h = [0u8; 128];
        h[0..4].copy_from_slice(&(enc.len() as u32).to_le_bytes());
        h[5] = 0x10;
        data.write_all(&h).await.unwrap();
        data.write_all(&enc).await.unwrap();

        tokio::time::sleep(Duration::from_millis(300)).await;
        {
            let events = sink.0.lock().unwrap();
            assert!(
                matches!(&events[0], Event::SessionStarted { client, .. } if client == "Test iPhone")
            );
            assert!(events.iter().any(|e| matches!(e, Event::VideoFormat { width: 888, height: 1920, avcc: a, .. } if *a == avcc)));
            assert!(
                events.iter().any(|e| matches!(e, Event::VideoFrame { keyframe: true, data: d, .. } if *d == frame)),
                "decrypted frame must match: {events:?}"
            );
        }

        let (st, _, _) = c.request("TEARDOWN", "rtsp://127.0.0.1/1", &[], &[]).await;
        assert_eq!(st, 200);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(matches!(
            sink.0.lock().unwrap().last(),
            Some(Event::SessionEnded { .. })
        ));
        cancel.cancel();
    }

    #[tokio::test]
    async fn second_device_takes_over() {
        let (sink, shared, addr, cancel) = start(test_config()).await;
        let ekey = [0x11u8; 72];

        let mut a = connect(addr).await;
        handshake(&mut a, &ekey).await;
        assert_eq!(
            a.request("SETUP", "rtsp://x/1", &[], &setup1(&ekey))
                .await
                .0,
            200
        );

        let mut b = connect(addr).await;
        handshake(&mut b, &ekey).await;
        assert_eq!(
            b.request("SETUP", "rtsp://x/2", &[], &setup1(&ekey))
                .await
                .0,
            200
        );

        // Connection A must be closed by the receiver.
        let mut buf = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(2), a.stream.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 0);

        let events = sink.0.lock().unwrap().clone();
        let started: Vec<u64> = events
            .iter()
            .filter_map(|e| match e {
                Event::SessionStarted { session, .. } => Some(*session),
                _ => None,
            })
            .collect();
        assert_eq!(started.len(), 2);
        assert!(events
            .iter()
            .any(|e| matches!(e, Event::SessionEnded { session } if *session == started[0])));
        assert_eq!(shared.sessions.active_id(), Some(started[1]));
        cancel.cancel();
    }

    #[tokio::test]
    async fn password_is_required() {
        let mut cfg = test_config();
        cfg.access = Access::Password("secret".into());
        let (sink, _shared, addr, cancel) = start(cfg).await;
        let mut c = connect(addr).await;
        let ekey = [0x22u8; 72];
        handshake(&mut c, &ekey).await;

        let uri = "rtsp://127.0.0.1/99";
        let (st, headers, _) = c.request("SETUP", uri, &[], &setup1(&ekey)).await;
        assert_eq!(st, 401);
        let challenge = headers
            .iter()
            .find(|(k, _)| k == "WWW-Authenticate")
            .unwrap()
            .1
            .clone();
        let nonce = auth::parse_digest(&challenge).unwrap()["nonce"].clone();

        let digest = |pw: &str, nonce: &str| {
            use md5::{Digest, Md5};
            let h = |s: String| hex::encode(Md5::digest(s.as_bytes()));
            let ha1 = h(format!("AirPlay:raop:{pw}"));
            let ha2 = h(format!("SETUP:{uri}"));
            format!(
                r#"Digest username="AirPlay", realm="raop", nonce="{nonce}", uri="{uri}", response="{}""#,
                h(format!("{ha1}:{nonce}:{ha2}"))
            )
        };
        let (st, _, _) = c
            .request(
                "SETUP",
                uri,
                &[("Authorization", &digest("wrong", &nonce))],
                &setup1(&ekey),
            )
            .await;
        assert_eq!(st, 401);
        assert!(sink.0.lock().unwrap().is_empty());

        // A failed attempt issues a fresh nonce; fetch it and retry with the right password.
        let (st, headers, _) = c.request("SETUP", uri, &[], &setup1(&ekey)).await;
        assert_eq!(st, 401);
        let challenge = headers
            .iter()
            .find(|(k, _)| k == "WWW-Authenticate")
            .unwrap()
            .1
            .clone();
        let nonce2 = auth::parse_digest(&challenge).unwrap()["nonce"].clone();
        let auth_header = digest("secret", &nonce2);
        let (st, _, _) = c
            .request(
                "SETUP",
                uri,
                &[("Authorization", &auth_header)],
                &setup1(&ekey),
            )
            .await;
        assert_eq!(st, 200);
        assert!(matches!(
            sink.0.lock().unwrap()[0],
            Event::SessionStarted { .. }
        ));
        cancel.cancel();
    }

    #[tokio::test]
    async fn onscreen_code_is_shown() {
        let mut cfg = test_config();
        cfg.access = Access::OnscreenCode;
        let (sink, _shared, addr, cancel) = start(cfg).await;
        let mut c = connect(addr).await;
        let ekey = [0x44u8; 72];
        handshake(&mut c, &ekey).await;
        let (st, _, _) = c.request("SETUP", "rtsp://x/1", &[], &setup1(&ekey)).await;
        assert_eq!(st, 401);
        assert!(
            matches!(&sink.0.lock().unwrap()[0], Event::ShowAccessCode { code } if code.len() == 4)
        );
        cancel.cancel();
    }

    #[tokio::test]
    async fn end_to_end_audio_stream() {
        let (sink, _shared, addr, cancel) = start(test_config()).await;
        let mut c = connect(addr).await;
        let ekey = [0x55u8; 72];
        let key = handshake(&mut c, &ekey).await;
        assert_eq!(
            c.request("SETUP", "rtsp://x/1", &[], &setup1(&ekey))
                .await
                .0,
            200
        );

        let body = bplist(dict(vec![(
            "streams",
            Value::Array(vec![dict(vec![
                ("type", Value::Integer(96u64.into())),
                ("ct", Value::Integer(audio::CT_AAC_LC.into())),
                ("spf", Value::Integer(1024u64.into())),
            ])]),
        )]));
        let (st, _, resp) = c.request("SETUP", "rtsp://x/1", &[], &body).await;
        assert_eq!(st, 200);
        let port = data_port(&resp);

        // Silent AAC-LC stereo frames, encrypted like an Apple device does (iv = eiv = 0).
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let frame = [0x21u8, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];
        for seq in 0..6u16 {
            // 20 bytes: the first 16 are AES-CBC encrypted, the 4-byte tail stays plain.
            // Trailing zero bytes after the AAC END element are ignored by the decoder.
            let mut payload = frame.to_vec();
            payload.resize(20, 0);
            audio::encrypt_payload(&key, &[0u8; 16], &mut payload);
            let mut pkt = vec![0x80, 0x60];
            pkt.extend_from_slice(&seq.to_be_bytes());
            pkt.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
            pkt.extend_from_slice(&payload);
            udp.send_to(&pkt, ("127.0.0.1", port)).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let n = sink.1.samples.lock().unwrap().len();
        assert!(n >= 2 * 1024 * 4, "expected decoded audio, got {n} samples");

        // Volume and flush are routed to the audio stream.
        let (st, _, _) = c
            .request(
                "SET_PARAMETER",
                "rtsp://x/1",
                &[("Content-Type", "text/parameters")],
                b"volume: -144.000000
",
            )
            .await;
        assert_eq!(st, 200);
        assert_eq!(c.request("FLUSH", "rtsp://x/1", &[], &[]).await.0, 200);
        assert!(sink.1.take_flush());
        cancel.cancel();
    }
}
