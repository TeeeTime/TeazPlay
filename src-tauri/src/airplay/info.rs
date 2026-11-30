//! `GET /info` response describing the receiver's capabilities.

use crate::airplay::mdns::{airplay_txt, raop_txt, txt_wire};
use crate::airplay::{ReceiverConfig, FEATURES, MODEL, SOURCE_VERSION};
use plist::{Dictionary, Value};

fn uint(v: u64) -> Value {
    Value::Integer(v.into())
}

fn dict(entries: Vec<(&str, Value)>) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in entries {
        d.insert(k.to_string(), v);
    }
    Value::Dictionary(d)
}

pub fn info_plist(cfg: &ReceiverConfig) -> Value {
    let audio_format = |t: u64| {
        dict(vec![
            ("type", uint(t)),
            ("audioInputFormats", uint(0x3fffffc)),
            ("audioOutputFormats", uint(0x3fffffc)),
        ])
    };
    let audio_latency = |t: u64| {
        dict(vec![
            ("type", uint(t)),
            ("audioType", Value::String("default".into())),
            ("inputLatencyMicros", uint(0)),
            ("outputLatencyMicros", Value::Boolean(false)),
        ])
    };
    let display = dict(vec![
        (
            "uuid",
            Value::String("e0ff8a27-6738-3d56-8a16-cc53aacee925".into()),
        ),
        ("widthPhysical", uint(0)),
        ("heightPhysical", uint(0)),
        ("width", uint(cfg.width as u64)),
        ("height", uint(cfg.height as u64)),
        ("widthPixels", uint(cfg.width as u64)),
        ("heightPixels", uint(cfg.height as u64)),
        ("rotation", Value::Boolean(false)),
        ("refreshRate", Value::Real(1.0 / cfg.max_fps.max(1) as f64)),
        ("maxFPS", uint(cfg.max_fps as u64)),
        ("overscanned", Value::Boolean(false)),
        ("features", uint(14)),
    ]);

    dict(vec![
        ("txtAirPlay", Value::Data(txt_wire(&airplay_txt(cfg)))),
        ("txtRAOP", Value::Data(txt_wire(&raop_txt(cfg)))),
        ("deviceID", Value::String(cfg.device_id.clone())),
        ("macAddress", Value::String(cfg.device_id.clone())),
        ("pk", Value::Data(cfg.public_key().to_vec())),
        ("features", uint(FEATURES)),
        ("name", Value::String(cfg.name.clone())),
        ("pi", Value::String(cfg.pi.clone())),
        ("vv", uint(2)),
        ("statusFlags", uint(68)),
        ("keepAliveLowPower", Value::Boolean(true)),
        ("sourceVersion", Value::String(SOURCE_VERSION.into())),
        ("keepAliveSendStatsAsBody", Value::Boolean(true)),
        ("model", Value::String(MODEL.into())),
        (
            "audioLatencies",
            Value::Array(vec![audio_latency(100), audio_latency(101)]),
        ),
        (
            "audioFormats",
            Value::Array(vec![audio_format(100), audio_format(101)]),
        ),
        ("displays", Value::Array(vec![display])),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::airplay::tests::test_config;

    #[test]
    fn info_contains_display_and_serializes() {
        let cfg = test_config();
        let v = info_plist(&cfg);
        let d = v.as_dictionary().unwrap();
        assert_eq!(d.get("name").unwrap().as_string(), Some("Test Receiver"));
        let disp = d.get("displays").unwrap().as_array().unwrap()[0]
            .as_dictionary()
            .unwrap();
        assert_eq!(disp.get("width").unwrap().as_unsigned_integer(), Some(1920));
        let mut buf = Vec::new();
        plist::to_writer_binary(&mut buf, &v).unwrap();
        assert!(buf.starts_with(b"bplist00"));
    }
}
