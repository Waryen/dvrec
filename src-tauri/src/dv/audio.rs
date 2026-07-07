//! Preview audio: the mirror of video decoding for the DV preview path. A
//! [`DvAudioDecoder`] turns a raw [`DvFrame`] into one frame-worth of PCM (an
//! [`AudioFrame`]); [`MinimalDvAudioDecoder`] is the matched reader of the
//! synthetic fixture's tone descriptor ([`crate::dv::synth`]), the audio analog
//! of [`crate::dv::decoder::MinimalDvDecoder`]. The PCM crosses to the webview,
//! which plays it and drives the L/R level meters (ADR-0007).

use super::{synth, DvFrame, VideoStandard};

/// Preview audio is 48 kHz, 16-bit, stereo on both DV standards.
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Interleaved stereo: two samples (L, R) per audio sample-frame.
pub const AUDIO_CHANNELS: usize = 2;

/// Peak a synthetic tone reaches — below i16 full scale, leaving headroom.
const TONE_PEAK: f32 = 30_000.0;

/// One video-frame-worth of decoded PCM: interleaved stereo (L, R, L, R, …)
/// 16-bit samples at [`AUDIO_SAMPLE_RATE`]. `samples.len()` is
/// `frame_count * AUDIO_CHANNELS`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioFrame {
    pub samples: Vec<i16>,
}

impl AudioFrame {
    /// `frame_count` stereo sample-frames of silence.
    pub fn silent(frame_count: usize) -> Self {
        AudioFrame {
            samples: vec![0; frame_count * AUDIO_CHANNELS],
        }
    }

    /// Number of stereo sample-frames (L+R pairs) this carries.
    pub fn frame_count(&self) -> usize {
        self.samples.len() / AUDIO_CHANNELS
    }

    pub fn is_silent(&self) -> bool {
        self.samples.iter().all(|&s| s == 0)
    }

    /// Little-endian bytes, as the PCM crosses the IPC boundary to the webview
    /// (which reads it back as an `Int16Array`).
    pub fn to_le_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.samples.len() * 2);
        for &sample in &self.samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }
}

/// Turns a raw [`DvFrame`] into one frame of preview audio — the audio-side
/// mirror of [`crate::dv::DvDecoder`]. A full DV audio decoder can replace the
/// minimal one behind this seam without touching the pipeline above.
pub trait DvAudioDecoder {
    fn decode(&self, frame: &DvFrame) -> AudioFrame;
}

/// Renders the synthetic fixture's per-frame tone descriptor to PCM. Frames
/// that carry no synthetic tone — dropouts, pre-decoded envelopes (the Firewire
/// spike), raw DV — decode to silence, so a preview without real audio is quiet
/// rather than noisy.
pub struct MinimalDvAudioDecoder;

impl DvAudioDecoder for MinimalDvAudioDecoder {
    fn decode(&self, frame: &DvFrame) -> AudioFrame {
        let standard = VideoStandard::of_frame(frame).unwrap_or(VideoStandard::Pal);
        let frame_count = standard.audio_samples_per_frame();
        match synth::read_tone(frame.as_bytes()) {
            Some(tone) => render_tone(tone, frame_count),
            None => AudioFrame::silent(frame_count),
        }
    }
}

/// Renders one video frame's worth of interleaved stereo PCM for a sine `tone`.
/// A zero frequency or amplitude is silence. Each channel carries the same tone
/// (a camcorder's mono mic feeds both), so the L/R meters read together. When
/// the frequency is a whole multiple of the frame rate the frame holds an
/// integer number of cycles, so successive frames meet without a click.
pub fn render_tone(tone: synth::SynthTone, frame_count: usize) -> AudioFrame {
    if tone.freq_hz == 0 || tone.amplitude == 0 {
        return AudioFrame::silent(frame_count);
    }
    let peak = tone.amplitude as f32 / u8::MAX as f32 * TONE_PEAK;
    let step = std::f32::consts::TAU * tone.freq_hz as f32 / AUDIO_SAMPLE_RATE as f32;
    let mut samples = Vec::with_capacity(frame_count * AUDIO_CHANNELS);
    for i in 0..frame_count {
        let sample = (peak * (step * i as f32).sin()).round() as i16;
        samples.push(sample); // left
        samples.push(sample); // right
    }
    AudioFrame { samples }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::synth::{self, SynthTone};

    fn peak(frame: &AudioFrame) -> i16 {
        frame.samples.iter().copied().map(i16::abs).max().unwrap_or(0)
    }

    #[test]
    fn a_silent_frame_has_the_right_length_and_no_signal() {
        let frame = AudioFrame::silent(1920);

        assert_eq!(frame.frame_count(), 1920);
        assert_eq!(frame.samples.len(), 1920 * AUDIO_CHANNELS);
        assert!(frame.is_silent());
    }

    #[test]
    fn renders_a_tone_as_full_length_stereo_pcm_within_headroom() {
        let frame = render_tone(
            SynthTone {
                freq_hz: 500,
                amplitude: 255,
            },
            1920,
        );

        assert_eq!(frame.frame_count(), 1920);
        assert!(!frame.is_silent(), "an audible tone is not silence");
        assert!(
            peak(&frame) <= TONE_PEAK.ceil() as i16,
            "the tone must stay below full scale for headroom",
        );
        // Same tone in both channels: every L equals its R.
        assert!(
            frame.samples.chunks(2).all(|lr| lr[0] == lr[1]),
            "left and right carry the same tone",
        );
    }

    #[test]
    fn a_multiple_of_the_frame_rate_holds_whole_cycles_so_frames_meet_cleanly() {
        // 500 Hz over a 1920-sample PAL frame is exactly 20 cycles, so the
        // frame both starts and would continue from phase zero — click-free.
        let frame = render_tone(
            SynthTone {
                freq_hz: 500,
                amplitude: 200,
            },
            1920,
        );

        assert_eq!(frame.samples[0], 0, "a whole-cycle tone starts at zero phase");
        assert_eq!(frame.samples[1], 0);
    }

    #[test]
    fn a_zero_amplitude_or_frequency_tone_is_silence() {
        assert!(render_tone(SynthTone { freq_hz: 440, amplitude: 0 }, 100).is_silent());
        assert!(render_tone(SynthTone { freq_hz: 0, amplitude: 200 }, 100).is_silent());
        assert!(render_tone(SynthTone::SILENT, 100).is_silent());
    }

    #[test]
    fn decodes_a_synthetic_frames_tone_to_matching_pcm() {
        let tone = SynthTone {
            freq_hz: 400,
            amplitude: 180,
        };
        let frame = synth::encode_frame_with_audio(VideoStandard::Pal, [1, 2, 3], tone);

        let audio = MinimalDvAudioDecoder.decode(&frame);

        assert_eq!(
            audio,
            render_tone(tone, VideoStandard::Pal.audio_samples_per_frame()),
            "decoding a synthetic frame renders its declared tone",
        );
        assert_eq!(audio.frame_count(), 1920);
    }

    #[test]
    fn decodes_an_ntsc_frame_at_the_ntsc_sample_count() {
        let audio = MinimalDvAudioDecoder.decode(&synth::encode_frame_with_audio(
            VideoStandard::Ntsc,
            [0, 0, 0],
            SynthTone {
                freq_hz: 400,
                amplitude: 180,
            },
        ));

        assert_eq!(
            audio.frame_count(),
            VideoStandard::Ntsc.audio_samples_per_frame(),
            "an NTSC frame carries NTSC's per-frame sample count, not PAL's",
        );
    }

    #[test]
    fn decodes_a_dropout_frame_to_silence() {
        let audio = MinimalDvAudioDecoder.decode(&synth::encode_dropout(VideoStandard::Pal));

        assert!(audio.is_silent(), "a dropout carries no audio");
        assert_eq!(audio.frame_count(), 1920, "silence still fills the frame slot");
    }

    #[test]
    fn decodes_a_predecoded_envelope_to_silence() {
        // The Firewire spike's pre-decoded envelope declares no synthetic tone.
        let image = crate::dv::decoder::RgbImage::solid(4, 2, [10, 20, 30]);
        let frame = crate::dv::decoder::encode_predecoded(&image);

        assert!(
            MinimalDvAudioDecoder.decode(&frame).is_silent(),
            "a pre-decoded frame has no synthetic audio to render",
        );
    }

    #[test]
    fn to_le_bytes_lays_samples_out_little_endian() {
        let frame = AudioFrame {
            samples: vec![0x0102, -2],
        };

        assert_eq!(
            frame.to_le_bytes(),
            vec![0x02, 0x01, 0xFE, 0xFF],
            "each i16 sample serializes little-endian for the webview",
        );
    }
}
