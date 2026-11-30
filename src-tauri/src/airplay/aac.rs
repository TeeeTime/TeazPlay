//! Safe wrapper around the FFmpeg-based AAC decoder in `native/teaz_audio.c`.

use std::ffi::c_int;
use std::ptr::NonNull;

#[repr(C)]
struct RawDecoder {
    _private: [u8; 0],
}

extern "C" {
    fn teaz_audio_open(
        asc: *const u8,
        asc_len: c_int,
        sample_rate: c_int,
        channels: c_int,
        out_rate: c_int,
    ) -> *mut RawDecoder;
    fn teaz_audio_decode(
        d: *mut RawDecoder,
        data: *const u8,
        len: c_int,
        out: *mut f32,
        capacity: c_int,
    ) -> c_int;
    fn teaz_audio_close(d: *mut RawDecoder);
}

/// AudioSpecificConfig for AAC-ELD, 44.1 kHz, stereo, 480 samples/frame (AirPlay mirroring).
pub const ASC_AAC_ELD: [u8; 4] = [0xF8, 0xE8, 0x50, 0x00];
/// AudioSpecificConfig for AAC-LC, 44.1 kHz, stereo.
pub const ASC_AAC_LC: [u8; 2] = [0x12, 0x10];

/// Max stereo frames produced per packet (1024 samples upsampled to 192 kHz is ~4.5k).
const OUT_CAPACITY: usize = 8192;

pub struct AacDecoder {
    raw: NonNull<RawDecoder>,
    out: Vec<f32>,
}

// SAFETY: the decoder is only used from one thread at a time (&mut self); FFmpeg decoder
// contexts are not tied to the creating thread.
unsafe impl Send for AacDecoder {}

impl AacDecoder {
    /// Opens a decoder for 44.1 kHz stereo input, resampling to `out_rate`.
    pub fn new(asc: &[u8], out_rate: u32) -> Option<Self> {
        // SAFETY: pointer/length describe a valid slice; FFmpeg copies the data.
        let raw = unsafe {
            teaz_audio_open(
                asc.as_ptr(),
                asc.len() as c_int,
                44_100,
                2,
                out_rate as c_int,
            )
        };
        NonNull::new(raw).map(|raw| Self {
            raw,
            out: vec![0.0; OUT_CAPACITY * 2],
        })
    }

    /// Decodes one AAC access unit into interleaved stereo f32 samples.
    pub fn decode(&mut self, packet: &[u8]) -> Result<&[f32], i32> {
        if packet.is_empty() {
            return Ok(&[]);
        }
        // SAFETY: `out` has room for OUT_CAPACITY stereo frames; the decoder never writes more.
        let n = unsafe {
            teaz_audio_decode(
                self.raw.as_ptr(),
                packet.as_ptr(),
                packet.len() as c_int,
                self.out.as_mut_ptr(),
                OUT_CAPACITY as c_int,
            )
        };
        if n < 0 {
            return Err(n);
        }
        Ok(&self.out[..n as usize * 2])
    }
}

impl Drop for AacDecoder {
    fn drop(&mut self) {
        // SAFETY: raw came from teaz_audio_open and is freed exactly once.
        unsafe { teaz_audio_close(self.raw.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_eld_and_lc() {
        assert!(AacDecoder::new(&ASC_AAC_ELD, 48_000).is_some());
        assert!(AacDecoder::new(&ASC_AAC_LC, 44_100).is_some());
    }

    #[test]
    fn rejects_garbage_without_crashing() {
        let mut d = AacDecoder::new(&ASC_AAC_ELD, 48_000).unwrap();
        for len in [1usize, 7, 64, 500] {
            let junk: Vec<u8> = (0..len).map(|i| (i * 97 + 13) as u8).collect();
            match d.decode(&junk) {
                Ok(samples) => assert!(samples.len() % 2 == 0),
                Err(code) => assert!(code < 0),
            }
        }
        assert_eq!(d.decode(&[]).unwrap().len(), 0);
    }

    /// A silent AAC-LC stereo access unit (CPE with no spectral data) decodes to 1024 frames.
    #[test]
    fn decodes_silent_lc_frame() {
        let mut d = AacDecoder::new(&ASC_AAC_LC, 44_100).unwrap();
        let silent = [0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];
        let mut total = 0;
        for _ in 0..4 {
            let s = d.decode(&silent).expect("valid frame");
            assert!(s.iter().all(|v| v.abs() < 1e-3));
            total += s.len() / 2;
        }
        assert!(total >= 3 * 1024, "decoded {total} frames");
    }
}
