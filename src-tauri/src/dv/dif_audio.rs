//! Real DV audio decoding (issue #27): [`DifDvAudioDecoder`] extracts PCM
//! directly from a raw DV frame's audio DIF blocks, the full-fidelity
//! `DvAudioDecoder` behind ADR-0007's seam that [`crate::dv::audio::
//! MinimalDvAudioDecoder`] stands in for today. Undecodable input (wrong
//! length, no AAUX AS pack, an unsupported quantization) decodes to silence —
//! matching that seam's "quiet, never noisy" contract.
//!
//! ## Sources
//!
//! Bit positions and tables here are IEC 61834-2 / SMPTE-314M conventions as
//! implemented by libdv and ffmpeg's DV muxer/demuxer
//! (`libavformat/dvenc.c`'s `dv_write_pack`/`dv_inject_audio` and `dv.c`'s
//! `dv_extract_audio`/`dv_extract_pack`) — the same code that produced and
//! verifies this module's fixture oracles (`src-tauri/fixtures/generate-
//! reference.sh`, `handmade-pal-tone1k-32k12.dv`), so the layout below is
//! cross-checked against a second independent implementation rather than
//! guessed once.
//!
//! ## DIF block walking
//!
//! Each of a frame's `standard.dif_sequences()` 150-block DIF sequences opens
//! with a header block, 2 SUBCODE blocks, 3 VAUX blocks, then interleaves 9
//! audio DIF blocks among the remaining 135 video blocks: one audio block,
//! then 15 video blocks, repeated 9× ([`AUDIO_BLOCK_POSITIONS`]). An audio DIF
//! block is a 3-byte block ID, a 5-byte AAUX pack, then 72 bytes of audio
//! payload.
//!
//! ## AAUX Source (AS) pack (header byte 0x50)
//!
//! Byte layout (header, PC1, PC2, PC3, PC4):
//! - PC1 bits 0-5: AF SIZE — this frame's per-channel sample count, as the
//!   difference above [`StandardAudioParams::audio_min_samples`] (indexed by
//!   the PC4 SMP field below). PC1 bits 6-7 are reserved/locked-mode flags,
//!   not modeled.
//! - PC4 bits 3-5: SMP, the sample rate — 0 = 48 kHz, 1 = 44.1 kHz, 2 = 32
//!   kHz ([`AUDIO_FREQUENCIES_HZ`]).
//! - PC4 bits 0-2: QU, the quantization — 0 = 16-bit linear, 1 = 12-bit
//!   nonlinear (companded); other values are unsupported and undecodable.
//!
//! A frame typically repeats the AS pack across several of its audio blocks
//! for ECC redundancy (real tape) or verbatim in every block (this module's
//! handmade fixture); [`find_as_pack`] takes the first valid occurrence,
//! mirroring [`crate::dv::metadata`]'s pack-scanning convention.
//!
//! ## 16-bit linear samples
//!
//! Every audio DIF block's 72-byte payload holds 36 big-endian `i16` samples,
//! shuffled across the frame's DIF sequences and audio blocks by
//! [`StandardAudioParams::shuffle`]: sequence `i`, audio block `j`, sample
//! pair `k` (0-35) lands at output sample-slot
//! `shuffle[i][j] + k * audio_stride`. The shuffle table's first half of rows
//! (sequences `0..dif_sequences/2`) are channel L (even output slots), the
//! second half channel R (odd slots, since a shuffle row's R entry is always
//! its L counterpart + 1) — L and R interleave into one flat sample-slot
//! space by construction, matching [`crate::dv::audio::AudioFrame`]'s layout
//! directly. A slot at or beyond the frame's actual sample count (a shorter
//! non-48-kHz or NTSC-unlocked frame) is left unwritten. The wire value
//! `0x8000` is the format's "invalid sample" marker and decodes to silence
//! (0), not its literal (very loud) value.
//!
//! ## 12-bit nonlinear samples (32 kHz, 2 stereo pairs)
//!
//! Three bytes carry two 12-bit samples (`lc`, `rc`); [`expand_12_to_16`] is
//! ffmpeg/libdv's companding curve, expanding a signed 12-bit magnitude to a
//! 16-bit linear one. The value `0x800` is this mode's invalid-sample marker.
//! The frame's first half of DIF sequences carries the first stereo pair
//! (mapped to L/R here), the second half a second pair this decoder drops —
//! matching this codebase's stereo-only [`crate::dv::audio::AudioFrame`].
//!
//! ## Resampling
//!
//! 44.1 kHz and 32 kHz frames are linearly resampled per frame to
//! `standard.audio_samples_per_frame()` at 48 kHz ([`resample_stereo_linear`]).
//! Locked-audio PAL is a constant 1920 samples/frame; NTSC's per-frame count
//! is read from the AS pack rather than assumed, so an unlocked NTSC stream's
//! natural jitter (~1580-1620) passes through as the returned frame's length.

use super::audio::{AudioFrame, DvAudioDecoder, AUDIO_CHANNELS};
use super::synth::{DIF_BLOCK_BYTES, SEQUENCE_BYTES};
use super::{DvFrame, VideoStandard};

/// Position, within a 150-block DIF sequence, of each of the 9 audio DIF
/// blocks: one precedes every run of 15 video blocks (block 0 is the header,
/// 1-2 SUBCODE, 3-5 VAUX).
const AUDIO_BLOCK_POSITIONS: [usize; 9] = [6, 22, 38, 54, 70, 86, 102, 118, 134];

/// Bytes of block-ID prefix ahead of an audio DIF block's AAUX pack.
const AUDIO_BLOCK_ID_BYTES: usize = 3;
/// Bytes of the AAUX pack (header, PC1, PC2, PC3, PC4).
const AAUX_PACK_BYTES: usize = 5;
/// Offset of the raw audio payload within an audio DIF block, after the ID
/// and pack.
const AUDIO_DATA_OFFSET: usize = AUDIO_BLOCK_ID_BYTES + AAUX_PACK_BYTES;
/// Bytes of raw audio payload per audio DIF block.
const AUDIO_DATA_BYTES: usize = DIF_BLOCK_BYTES - AUDIO_DATA_OFFSET;

/// AAUX Source (AS) pack header byte.
const AAUX_AS_PACK_HEADER: u8 = 0x50;

/// PC4 QU (quantization) codes this decoder understands.
const QUANT_16BIT_LINEAR: u8 = 0;
const QUANT_12BIT_NONLINEAR: u8 = 1;

/// PC4 SMP (sample rate) codes index into this table (Hz): 0 = 48 kHz,
/// 1 = 44.1 kHz, 2 = 32 kHz.
const AUDIO_FREQUENCIES_HZ: [u32; 3] = [48_000, 44_100, 32_000];

/// A located, structurally valid AAUX AS pack: enough to know how to read the
/// frame's audio, before any per-standard shuffle/stride is applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AsPack {
    quant: u8,
    freq_index: usize,
    /// Actual per-channel sample count this frame carries (AF SIZE plus the
    /// standard/rate's base — see [`StandardAudioParams::audio_min_samples`]).
    sample_count: usize,
}

/// Per-standard audio geometry: the shuffle table and stride the 16- and
/// 12-bit unshufflers index by, and the base sample counts AF SIZE is added
/// to.
struct StandardAudioParams {
    audio_stride: usize,
    /// Base sample count per [`AUDIO_FREQUENCIES_HZ`] index; the AS pack's AF
    /// SIZE field is the amount *above* this base.
    audio_min_samples: [usize; 3],
    /// One row per DIF sequence; the first `dif_sequences/2` rows are channel
    /// L, the rest channel R.
    shuffle: &'static [[u8; 9]],
}

fn standard_audio_params(standard: VideoStandard) -> StandardAudioParams {
    match standard {
        VideoStandard::Pal => StandardAudioParams {
            audio_stride: 108,
            audio_min_samples: [1896, 1742, 1264],
            shuffle: &AUDIO_SHUFFLE_625,
        },
        VideoStandard::Ntsc => StandardAudioParams {
            audio_stride: 90,
            audio_min_samples: [1580, 1452, 1053],
            shuffle: &AUDIO_SHUFFLE_525,
        },
    }
}

/// Per-DIF-sequence, per-audio-block output sample-slot base for 625/50
/// (PAL)'s 12 DIF sequences; rows 0-5 are channel L, 6-11 channel R (each row
/// R = its L counterpart + 1, which is what makes L/R interleave correctly —
/// see the module doc).
const AUDIO_SHUFFLE_625: [[u8; 9]; 12] = [
    [0, 36, 72, 26, 62, 98, 16, 52, 88],
    [6, 42, 78, 32, 68, 104, 22, 58, 94],
    [12, 48, 84, 2, 38, 74, 28, 64, 100],
    [18, 54, 90, 8, 44, 80, 34, 70, 106],
    [24, 60, 96, 14, 50, 86, 4, 40, 76],
    [30, 66, 102, 20, 56, 92, 10, 46, 82],
    [1, 37, 73, 27, 63, 99, 17, 53, 89],
    [7, 43, 79, 33, 69, 105, 23, 59, 95],
    [13, 49, 85, 3, 39, 75, 29, 65, 101],
    [19, 55, 91, 9, 45, 81, 35, 71, 107],
    [25, 61, 97, 15, 51, 87, 5, 41, 77],
    [31, 67, 103, 21, 57, 93, 11, 47, 83],
];

/// Same as [`AUDIO_SHUFFLE_625`] for 525/60 (NTSC)'s 10 DIF sequences; rows
/// 0-4 channel L, 5-9 channel R.
const AUDIO_SHUFFLE_525: [[u8; 9]; 10] = [
    [0, 30, 60, 20, 50, 80, 10, 40, 70],
    [6, 36, 66, 26, 56, 86, 16, 46, 76],
    [12, 42, 72, 2, 32, 62, 22, 52, 82],
    [18, 48, 78, 8, 38, 68, 28, 58, 88],
    [24, 54, 84, 14, 44, 74, 4, 34, 64],
    [1, 31, 61, 21, 51, 81, 11, 41, 71],
    [7, 37, 67, 27, 57, 87, 17, 47, 77],
    [13, 43, 73, 3, 33, 63, 23, 53, 83],
    [19, 49, 79, 9, 39, 69, 29, 59, 89],
    [25, 55, 85, 15, 45, 75, 5, 35, 65],
];

/// Extracts real PCM from a raw DV frame's audio DIF blocks — the
/// full-fidelity [`DvAudioDecoder`].
pub struct DifDvAudioDecoder;

impl DvAudioDecoder for DifDvAudioDecoder {
    fn decode(&self, frame: &DvFrame) -> AudioFrame {
        let standard = VideoStandard::of_frame(frame).unwrap_or(VideoStandard::Pal);
        let silence = || AudioFrame::silent(standard.audio_samples_per_frame());
        let bytes = frame.as_bytes();
        let params = standard_audio_params(standard);

        let Some(as_pack) = find_as_pack(bytes, standard, &params) else {
            return silence();
        };
        if as_pack.sample_count == 0 {
            return silence();
        }

        let native = match as_pack.quant {
            QUANT_16BIT_LINEAR => decode_16bit(bytes, standard, &params, as_pack.sample_count),
            QUANT_12BIT_NONLINEAR => decode_12bit(bytes, standard, &params, as_pack.sample_count),
            _ => return silence(), // find_as_pack already rejects any other QU code.
        };

        if as_pack.freq_index == 0 {
            // Already 48 kHz (PAL's constant 1920, or NTSC's own per-frame
            // count) — the returned frame's length follows the source as-is.
            AudioFrame { samples: native }
        } else {
            let target = standard.audio_samples_per_frame();
            AudioFrame {
                samples: resample_stereo_linear(&native, as_pack.sample_count, target),
            }
        }
    }
}

/// Linearly resamples interleaved-stereo `samples` (`in_frames` sample-frames)
/// to `out_frames` sample-frames — 44.1 kHz and 32 kHz audio's route to the
/// preview's fixed 48 kHz slot count. Quality is not the bar here (a per-frame
/// linear interpolation, not a proper polyphase filter): only that pitch and
/// non-silence survive resampling, per this module's doc.
fn resample_stereo_linear(samples: &[i16], in_frames: usize, out_frames: usize) -> Vec<i16> {
    if in_frames == 0 {
        return vec![0i16; out_frames * AUDIO_CHANNELS];
    }
    let mut out = Vec::with_capacity(out_frames * AUDIO_CHANNELS);
    for i in 0..out_frames {
        // Maps output frame i onto the input's [0, in_frames-1] span so both
        // endpoints line up exactly; a single input frame just repeats.
        let pos = if in_frames == 1 || out_frames == 1 {
            0.0
        } else {
            i as f64 * (in_frames - 1) as f64 / (out_frames - 1) as f64
        };
        let idx0 = pos.floor() as usize;
        let idx1 = (idx0 + 1).min(in_frames - 1);
        let frac = pos - idx0 as f64;
        for ch in 0..AUDIO_CHANNELS {
            let a = samples[idx0 * AUDIO_CHANNELS + ch] as f64;
            let b = samples[idx1 * AUDIO_CHANNELS + ch] as f64;
            out.push((a + (b - a) * frac).round() as i16);
        }
    }
    out
}

/// Decodes one frame's worth of 12-bit-nonlinear audio (32 kHz, 2 stereo
/// pairs): 3 bytes carry 2 companded 12-bit samples (`lc`, `rc`), expanded to
/// 16-bit linear by [`expand_12_to_16`]. Only the frame's first stereo pair —
/// DIF sequences `0..dif_sequences/2`, mapped L = channel 1, R = channel 2 —
/// is decoded; the second pair (the second half of the sequences) is dropped,
/// matching this codebase's stereo-only [`AudioFrame`]. The wire value
/// `0x800` is this mode's invalid-sample marker and decodes to silence.
fn decode_12bit(
    bytes: &[u8],
    standard: VideoStandard,
    params: &StandardAudioParams,
    sample_count: usize,
) -> Vec<i16> {
    let mut samples = vec![0i16; sample_count * AUDIO_CHANNELS];
    let valid_bytes = sample_count * AUDIO_CHANNELS * 2;
    let half_ch = standard.dif_sequences() / 2;

    for seq in 0..half_ch {
        let seq_start = seq * SEQUENCE_BYTES;
        for (j, &block_pos) in AUDIO_BLOCK_POSITIONS.iter().enumerate() {
            let block_start = seq_start + block_pos * DIF_BLOCK_BYTES;
            let Some(block) = bytes.get(block_start..block_start + DIF_BLOCK_BYTES) else {
                continue;
            };
            let data = &block[AUDIO_DATA_OFFSET..];
            // Each 3-byte group packs 2 twelve-bit samples: d and d+1 hold
            // the high 8 bits of L and R, d+2 the low nibble of each.
            for (k, d) in (0..AUDIO_DATA_BYTES - 2).step_by(3).enumerate() {
                let lc12 = ((data[d] as u16) << 4) | (data[d + 2] as u16 >> 4);
                let rc12 = ((data[d + 1] as u16) << 4) | (data[d + 2] as u16 & 0x0f);
                let lc = if lc12 == 0x800 { 0 } else { expand_12_to_16(lc12) };
                let rc = if rc12 == 0x800 { 0 } else { expand_12_to_16(rc12) };

                let l_slot = params.shuffle[seq][j] as usize + k * params.audio_stride;
                let r_slot = params.shuffle[seq + half_ch][j] as usize + k * params.audio_stride;
                if l_slot * 2 < valid_bytes {
                    samples[l_slot] = lc;
                }
                if r_slot * 2 < valid_bytes {
                    samples[r_slot] = rc;
                }
            }
        }
    }
    samples
}

/// Expands a signed 12-bit companded sample (`raw12` in `0..0x1000`,
/// two's-complement) to a linear 16-bit one — the DV audio companding curve
/// (ffmpeg/libdv's `dv_audio_12to16`): a piecewise floating-point-style
/// expansion, near-linear around zero and coarser toward the extremes.
fn expand_12_to_16(raw12: u16) -> i16 {
    let sample: u16 = if raw12 < 0x800 { raw12 } else { raw12 | 0xf000 };
    let shift = (sample & 0xf00) >> 8;
    let result: u16 = if !(0x2..=0xd).contains(&shift) {
        sample
    } else if shift < 0x8 {
        let shift = shift - 1;
        sample.wrapping_sub(256 * shift) << shift
    } else {
        let shift = 0xe - shift;
        (sample.wrapping_add(256 * shift + 1) << shift).wrapping_sub(1)
    };
    result as i16
}

/// Decodes one frame's worth of 16-bit-linear audio: every audio DIF block's
/// 72-byte payload is 36 big-endian `i16` samples, unshuffled per the module
/// doc into a flat interleaved-stereo buffer of `sample_count` sample-frames.
/// A sample-slot at or beyond `sample_count` (this frame's actual audio,
/// which may be shorter than the shuffle table's full span) is left silent.
fn decode_16bit(
    bytes: &[u8],
    standard: VideoStandard,
    params: &StandardAudioParams,
    sample_count: usize,
) -> Vec<i16> {
    let mut samples = vec![0i16; sample_count * AUDIO_CHANNELS];
    let valid_bytes = sample_count * AUDIO_CHANNELS * 2; // the `of` bound below is stated in bytes, matching the wire format's own accounting.

    for seq in 0..standard.dif_sequences() {
        let seq_start = seq * SEQUENCE_BYTES;
        for (j, &block_pos) in AUDIO_BLOCK_POSITIONS.iter().enumerate() {
            let block_start = seq_start + block_pos * DIF_BLOCK_BYTES;
            let Some(block) = bytes.get(block_start..block_start + DIF_BLOCK_BYTES) else {
                continue;
            };
            let data = &block[AUDIO_DATA_OFFSET..];
            for (k, d) in (0..AUDIO_DATA_BYTES).step_by(2).enumerate() {
                let slot = params.shuffle[seq][j] as usize + k * params.audio_stride;
                if slot * 2 >= valid_bytes {
                    continue;
                }
                let sample = i16::from_be_bytes([data[d], data[d + 1]]);
                samples[slot] = if sample == i16::MIN {
                    0 // DV's invalid/error-sample marker (wire value 0x8000).
                } else {
                    sample
                };
            }
        }
    }
    samples
}

/// Scans every audio DIF block in the frame for the first structurally valid
/// AAUX AS pack (mirrors [`crate::dv::metadata`]'s redundant-pack-scan
/// convention). `None` when the frame is too short to hold a full audio
/// block at any scanned position, no block carries the AS header, or the one
/// found declares a frequency/quantization this decoder does not understand.
fn find_as_pack(
    bytes: &[u8],
    standard: VideoStandard,
    params: &StandardAudioParams,
) -> Option<AsPack> {
    for seq in 0..standard.dif_sequences() {
        let seq_start = seq * SEQUENCE_BYTES;
        for &block_pos in &AUDIO_BLOCK_POSITIONS {
            let block_start = seq_start + block_pos * DIF_BLOCK_BYTES;
            let Some(block) = bytes.get(block_start..block_start + DIF_BLOCK_BYTES) else {
                continue;
            };
            let pack = &block[AUDIO_BLOCK_ID_BYTES..AUDIO_BLOCK_ID_BYTES + AAUX_PACK_BYTES];
            if pack[0] != AAUX_AS_PACK_HEADER {
                continue;
            }
            let freq_index = ((pack[4] >> 3) & 0x07) as usize;
            let quant = pack[4] & 0x07;
            if freq_index >= AUDIO_FREQUENCIES_HZ.len() {
                continue;
            }
            if quant != QUANT_16BIT_LINEAR && quant != QUANT_12BIT_NONLINEAR {
                continue;
            }
            let smpls = (pack[1] & 0x3f) as usize;
            return Some(AsPack {
                quant,
                freq_index,
                sample_count: params.audio_min_samples[freq_index] + smpls,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::{synth, NTSC_FRAME_BYTES, PAL_FRAME_BYTES};

    #[test]
    fn an_all_zero_pal_sized_frame_decodes_to_silence() {
        let frame = DvFrame::new(vec![0u8; PAL_FRAME_BYTES]);

        let audio = DifDvAudioDecoder.decode(&frame);

        assert!(audio.is_silent(), "an all-zero frame carries no AAUX AS pack");
        assert_eq!(audio.frame_count(), 1920, "still one PAL frame's worth of slots");
    }

    #[test]
    fn an_all_zero_ntsc_sized_frame_decodes_to_silence_at_the_ntsc_count() {
        let frame = DvFrame::new(vec![0u8; NTSC_FRAME_BYTES]);

        let audio = DifDvAudioDecoder.decode(&frame);

        assert!(audio.is_silent());
        assert_eq!(audio.frame_count(), VideoStandard::Ntsc.audio_samples_per_frame());
    }

    #[test]
    fn a_synthetic_frame_carries_no_real_aaux_pack_and_decodes_to_silence() {
        // synth::encode_frame's payload lives in sequence 0's header block,
        // clear of any audio DIF block — it declares no AAUX AS pack.
        let frame = synth::encode_frame(VideoStandard::Pal, [10, 20, 30]);

        let audio = DifDvAudioDecoder.decode(&frame);

        assert!(audio.is_silent());
        assert_eq!(audio.frame_count(), 1920);
    }

    #[test]
    fn a_torn_frame_decodes_to_silence_without_panicking() {
        let frame = DvFrame::new(vec![0u8; 1000]);

        let audio = DifDvAudioDecoder.decode(&frame);

        assert!(audio.is_silent(), "a frame too short to be a real standard carries no locatable audio");
        assert_eq!(
            audio.frame_count(),
            1920,
            "with no recognizable standard this decoder falls back to PAL's slot count",
        );
    }

    #[test]
    fn an_empty_frame_decodes_to_silence_without_panicking() {
        let frame = DvFrame::new(vec![]);

        let audio = DifDvAudioDecoder.decode(&frame);

        assert!(audio.is_silent());
    }

    /// ffmpeg (IEC 61834 reference encoder) fixtures, decoded per-frame
    /// against ffmpeg's own decode as the oracle (`generate-reference.sh`).
    mod reference_fixtures {
        use super::*;

        const PAL_48K_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-tone1k-48k.dv");
        const PAL_48K_PCM: &[u8] = include_bytes!("../../fixtures/reference-pal-tone1k-48k.pcm");
        const NTSC_48K_DV: &[u8] = include_bytes!("../../fixtures/reference-ntsc-tone1k-48k.dv");
        const NTSC_48K_PCM: &[u8] = include_bytes!("../../fixtures/reference-ntsc-tone1k-48k.pcm");
        const PAL_RED_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-red.dv");
        const PAL_44K1_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-tone1k-44k1.dv");
        const PAL_32K_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-tone1k-32k.dv");

        /// Reads an oracle .pcm (interleaved stereo s16 little-endian) into
        /// `i16` samples.
        fn read_pcm_i16(bytes: &[u8]) -> Vec<i16> {
            bytes
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect()
        }

        fn frames_of(clip: &[u8], frame_bytes: usize) -> impl Iterator<Item = DvFrame> + '_ {
            clip.chunks_exact(frame_bytes).map(|f| DvFrame::new(f.to_vec()))
        }

        #[test]
        fn pal_48k_16bit_matches_ffmpegs_decode_sample_exactly_per_frame() {
            let oracle = read_pcm_i16(PAL_48K_PCM);
            let oracle_frames: Vec<&[i16]> = oracle.chunks_exact(1920 * AUDIO_CHANNELS).collect();
            let frames: Vec<DvFrame> = frames_of(PAL_48K_DV, PAL_FRAME_BYTES).collect();

            assert_eq!(frames.len(), 4, "the PAL 48k fixture is 4 frames");
            assert_eq!(oracle_frames.len(), 4);

            for (n, (frame, expected)) in frames.iter().zip(oracle_frames.iter()).enumerate() {
                let audio = DifDvAudioDecoder.decode(frame);
                assert_eq!(audio.frame_count(), 1920, "frame {n}");
                assert_eq!(&audio.samples, expected, "frame {n} must match ffmpeg's decode exactly");
                assert!(!audio.is_silent(), "frame {n} carries an audible 1 kHz tone");
            }
        }

        #[test]
        fn ntsc_48k_16bit_matches_ffmpegs_decode_with_its_own_variable_per_frame_counts() {
            let oracle = read_pcm_i16(NTSC_48K_PCM);
            let frames: Vec<DvFrame> = frames_of(NTSC_48K_DV, NTSC_FRAME_BYTES).collect();
            assert_eq!(frames.len(), 4, "the NTSC 48k fixture is 4 frames");

            let mut decoded = Vec::new();
            for (n, frame) in frames.iter().enumerate() {
                let audio = DifDvAudioDecoder.decode(frame);
                assert!(
                    (1580..=1620).contains(&audio.frame_count()),
                    "frame {n} sample count {} must be near NTSC's nominal rate",
                    audio.frame_count(),
                );
                decoded.extend_from_slice(&audio.samples);
            }

            assert_eq!(
                decoded.len(),
                6406 * AUDIO_CHANNELS,
                "the 4 decoded frames' variable counts must sum to the oracle's total",
            );
            assert_eq!(decoded, oracle, "concatenated per-frame decodes must match the oracle exactly");
        }

        #[test]
        fn a_solid_color_fixture_still_decodes_its_shared_1khz_tone() {
            // Every solid-color reference fixture carries the same 1 kHz tone
            // as the tone1k fixtures, independent of the video content.
            let frame = DvFrame::new(PAL_RED_DV.to_vec());

            let audio = DifDvAudioDecoder.decode(&frame);

            assert_eq!(audio.frame_count(), 1920);
            assert!(!audio.is_silent(), "audio decoding must not depend on video content");
        }

        /// Zero-crossing frequency estimate of one channel of interleaved
        /// stereo PCM sampled at 48 kHz.
        fn estimated_hz(samples: &[i16]) -> f64 {
            let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
            let crossings = left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
            crossings as f64 / 2.0 * 48_000.0 / left.len() as f64
        }

        fn peak(samples: &[i16]) -> i32 {
            samples.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0)
        }

        #[test]
        fn a_44_1k_fixture_resamples_to_1920_samples_of_roughly_1khz_at_comparable_amplitude() {
            let reference_peak =
                peak(&DifDvAudioDecoder.decode(&frames_of(PAL_48K_DV, PAL_FRAME_BYTES).next().unwrap()).samples);

            for frame in frames_of(PAL_44K1_DV, PAL_FRAME_BYTES) {
                let audio = DifDvAudioDecoder.decode(&frame);

                assert_eq!(audio.frame_count(), 1920);
                assert!(!audio.is_silent());
                let hz = estimated_hz(&audio.samples);
                assert!((900.0..=1100.0).contains(&hz), "44.1k resampled tone estimated {hz} Hz");
                let ratio = peak(&audio.samples) as f64 / reference_peak as f64;
                assert!(
                    (0.8..=1.2).contains(&ratio),
                    "44.1k peak {} should be within ~20% of the 48k fixture's {reference_peak}",
                    peak(&audio.samples),
                );
            }
        }

        #[test]
        fn a_32k_fixture_resamples_to_1920_samples_of_roughly_1khz_at_comparable_amplitude() {
            let reference_peak =
                peak(&DifDvAudioDecoder.decode(&frames_of(PAL_48K_DV, PAL_FRAME_BYTES).next().unwrap()).samples);

            for frame in frames_of(PAL_32K_DV, PAL_FRAME_BYTES) {
                let audio = DifDvAudioDecoder.decode(&frame);

                assert_eq!(audio.frame_count(), 1920);
                assert!(!audio.is_silent());
                let hz = estimated_hz(&audio.samples);
                assert!((900.0..=1100.0).contains(&hz), "32k resampled tone estimated {hz} Hz");
                let ratio = peak(&audio.samples) as f64 / reference_peak as f64;
                assert!(
                    (0.8..=1.2).contains(&ratio),
                    "32k peak {} should be within ~20% of the 48k fixture's {reference_peak}",
                    peak(&audio.samples),
                );
            }
        }
    }

    /// Test-support 12-bit encoder: ffmpeg cannot *encode* 12-bit DV audio,
    /// so this hand-rolled writer builds the fixture instead. It is verified
    /// non-circularly by having system ffmpeg *decode* the result — ffmpeg
    /// ships an independent 12-bit reader (`libavformat/dv.c`'s
    /// `dv_extract_audio`) that this module's own [`decode_12bit`] must
    /// agree with.
    mod handmade_12bit {
        use super::*;
        use crate::dv::synth::HEADER_SECTION_ID;
        use crate::dv::{DSF_BYTE_OFFSET, DSF_PAL_BIT, PAL_FRAME_BYTES};

        /// PAL locked 32 kHz sample count per frame (audio_min_samples[2] +
        /// AF SIZE 16, matching `reference-pal-tone1k-32k.dv`'s own AS pack).
        const SAMPLE_COUNT: usize = 1280;
        const FREQ_INDEX_32K: usize = 2;

        /// Nearest-match inverse of [`expand_12_to_16`]: the smallest-error
        /// 12-bit code whose expansion reproduces `sample`. Brute force over
        /// the 4096-entry domain — this only ever runs in an ignored fixture
        /// generator, not on any hot path.
        fn compress_16_to_12(sample: i16) -> u16 {
            let target = sample as i32;
            let mut best_raw = 0u16;
            let mut best_diff = i32::MAX;
            for raw in 0..0x1000u16 {
                let diff = (expand_12_to_16(raw) as i32 - target).abs();
                if diff < best_diff {
                    best_diff = diff;
                    best_raw = raw;
                }
            }
            best_raw
        }

        /// Builds `frames` PAL DV frames carrying a `freq_hz` sine (linear
        /// peak `peak`) as 32 kHz/12-bit/4ch audio: the first stereo pair
        /// (channel 1 = L, channel 2 = R, both the tone) lives in DIF
        /// sequences `0..6`, the second pair (silence) in `6..12` — dropped
        /// by [`decode_12bit`], written anyway so the frame is realistic.
        /// Every audio block gets its own valid AAUX AS pack (no ECC
        /// redundancy needed here, unlike real tape) and every sequence gets
        /// the minimal header/DSF bytes real DV and [`VideoStandard::of_frame`]
        /// both key off — the `synth` skeleton's approach.
        pub(super) fn encode_clip(frames: usize, freq_hz: f64, peak: f64) -> Vec<u8> {
            let standard = VideoStandard::Pal;
            let params = standard_audio_params(standard);
            let half_ch = standard.dif_sequences() / 2;
            let af_size = (SAMPLE_COUNT - params.audio_min_samples[FREQ_INDEX_32K]) as u8;

            let mut clip = Vec::with_capacity(frames * PAL_FRAME_BYTES);
            let mut sample_index: u64 = 0;

            for _ in 0..frames {
                let mut bytes = vec![0u8; PAL_FRAME_BYTES];
                for seq in 0..standard.dif_sequences() {
                    let seq_start = seq * SEQUENCE_BYTES;
                    // A real header block's ID is 3 bytes (section type, DIF
                    // sequence number + reserved bits fixed at 0b111, and a
                    // reserved zero byte); byte 3 (the block's own first data
                    // byte) is conventionally all-ones below the DSF flag.
                    // ffmpeg's DV demuxer probe pattern-matches this exact
                    // shape (`dv_probe`'s `0x1f07003f` marker) to recognize
                    // the container at all — the fields our own decoder
                    // ignores (byte 1, byte 2, and byte 3's low bits) still
                    // have to be right for ffmpeg to accept this fixture.
                    bytes[seq_start] = HEADER_SECTION_ID;
                    bytes[seq_start + 1] = 0x07;
                    bytes[seq_start + DSF_BYTE_OFFSET] = DSF_PAL_BIT | 0x3f;
                }

                // Pair 0's tone for this frame, continuing phase from the
                // previous frame's last sample (1 kHz at 32 kHz divides the
                // 1280-sample frame into exactly 40 whole cycles, so this
                // matters only if `freq_hz` isn't chosen that way).
                let tone: Vec<i16> = (0..SAMPLE_COUNT)
                    .map(|n| {
                        let t = (sample_index + n as u64) as f64 / 32_000.0;
                        (peak * (std::f64::consts::TAU * freq_hz * t).sin()).round() as i16
                    })
                    .collect();
                sample_index += SAMPLE_COUNT as u64;

                for seq in 0..standard.dif_sequences() {
                    let seq_start = seq * SEQUENCE_BYTES;
                    let is_pair0 = seq < half_ch;
                    for (j, &block_pos) in AUDIO_BLOCK_POSITIONS.iter().enumerate() {
                        let block_start = seq_start + block_pos * DIF_BLOCK_BYTES;
                        let pack_start = block_start + AUDIO_BLOCK_ID_BYTES;

                        bytes[pack_start] = AAUX_AS_PACK_HEADER;
                        bytes[pack_start + 1] = (1 << 7) | (1 << 6) | af_size;
                        bytes[pack_start + 2] = (seq >= half_ch) as u8;
                        bytes[pack_start + 3] = (1 << 7) | (1 << 6) | (1 << 5); // dsf=1 (PAL), stype=0 (2ch)
                        bytes[pack_start + 4] =
                            (1 << 7) | ((FREQ_INDEX_32K as u8) << 3) | QUANT_12BIT_NONLINEAR;

                        let data_start = block_start + AUDIO_DATA_OFFSET;
                        for (k, d) in (0..AUDIO_DATA_BYTES - 2).step_by(3).enumerate() {
                            let (lc, rc) = if is_pair0 {
                                let l_slot = params.shuffle[seq][j] as usize + k * params.audio_stride;
                                let r_slot =
                                    params.shuffle[seq + half_ch][j] as usize + k * params.audio_stride;
                                let l = tone.get(l_slot).copied().unwrap_or(0);
                                let r = tone.get(r_slot).copied().unwrap_or(0);
                                (compress_16_to_12(l), compress_16_to_12(r))
                            } else {
                                (0u16, 0u16) // second pair: silence.
                            };
                            let i = data_start + d;
                            bytes[i] = (lc >> 4) as u8;
                            bytes[i + 1] = (rc >> 4) as u8;
                            bytes[i + 2] = (((lc & 0x0f) << 4) | (rc & 0x0f)) as u8;
                        }
                    }
                }

                clip.extend_from_slice(&bytes);
            }
            clip
        }

        /// Regenerates `handmade-pal-tone1k-32k12.dv` (3 PAL frames, 1 kHz
        /// tone, 32 kHz/12-bit/4ch) and its ffmpeg-verified oracle,
        /// `handmade-pal-tone1k-32k12.pcm`. Not part of the normal run —
        /// both files are checked in; regenerate with:
        ///   cargo test --features mock-source -- --ignored regenerate
        /// then re-verify with system ffmpeg before re-committing the oracle:
        ///   ffmpeg -f dv -i handmade-pal-tone1k-32k12.dv -vn -f s16le \
        ///     -c:a pcm_s16le handmade-pal-tone1k-32k12.pcm
        #[test]
        #[ignore]
        fn regenerate_the_handmade_12bit_fixture() {
            let clip = encode_clip(3, 1000.0, 16_000.0);

            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/handmade-pal-tone1k-32k12.dv");
            std::fs::write(path, &clip).expect("write handmade 12-bit fixture");
        }

        #[test]
        fn a_generated_frame_round_trips_through_this_modules_own_12bit_decoder() {
            let clip = encode_clip(1, 1000.0, 16_000.0);
            let frame = DvFrame::new(clip);

            let audio = DifDvAudioDecoder.decode(&frame);

            assert_eq!(audio.frame_count(), 1920, "32 kHz resamples up to the PAL 48 kHz slot count");
            assert!(!audio.is_silent());
        }

        #[test]
        fn expand_12_to_16_is_monotonic_and_fixes_zero_and_the_error_marker() {
            assert_eq!(expand_12_to_16(0), 0, "raw zero expands to silence");

            // Walk raw codes in *signed* order (-2048..=2047, two's
            // complement), not raw bit-pattern order — 0x800 sits right after
            // 0x7ff numerically as a 12-bit pattern, but represents -2048,
            // the other end of the signed range.
            let mut previous = i16::MIN;
            for signed in -2048i16..=2047 {
                if signed == -2048 {
                    continue; // the invalid-sample marker (raw 0x800), handled by its caller, not this curve.
                }
                let raw = (signed as u16) & 0x0fff;
                let expanded = expand_12_to_16(raw);
                assert!(
                    expanded >= previous,
                    "signed 12-bit {signed} (raw {raw:#x}) expanded to {expanded}, breaking monotonicity after {previous}",
                );
                previous = expanded;
            }
        }

        #[test]
        fn compress_16_to_12_is_a_reasonable_inverse_of_expand_12_to_16() {
            for sample in [-16000i16, -1000, -1, 0, 1, 1000, 16000] {
                let raw = compress_16_to_12(sample);
                let round_tripped = expand_12_to_16(raw);
                assert!(
                    (round_tripped as i32 - sample as i32).abs() <= 64,
                    "compressing {sample} to 12-bit and back gave {round_tripped}, too far off",
                );
            }
        }

        /// ffmpeg's own independent decode of `handmade-pal-tone1k-32k12.dv`
        /// (see the regeneration doc above) — the non-circular oracle for
        /// this module's 12-bit path, since ffmpeg cannot *encode* 12-bit DV
        /// to give us a from-spec fixture directly.
        const HANDMADE_12BIT_DV: &[u8] =
            include_bytes!("../../fixtures/handmade-pal-tone1k-32k12.dv");
        const HANDMADE_12BIT_PCM: &[u8] =
            include_bytes!("../../fixtures/handmade-pal-tone1k-32k12.pcm");

        #[test]
        fn handmade_12bit_fixture_matches_ffmpegs_independent_decode_pre_resample() {
            let oracle: Vec<i16> = HANDMADE_12BIT_PCM
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            let oracle_frames: Vec<&[i16]> =
                oracle.chunks_exact(SAMPLE_COUNT * AUDIO_CHANNELS).collect();
            assert_eq!(oracle_frames.len(), 3, "the fixture is 3 frames");

            let frames: Vec<DvFrame> = HANDMADE_12BIT_DV
                .chunks_exact(PAL_FRAME_BYTES)
                .map(|f| DvFrame::new(f.to_vec()))
                .collect();
            assert_eq!(frames.len(), 3);

            for (n, (frame, expected)) in frames.iter().zip(oracle_frames.iter()).enumerate() {
                // Called pre-resample (bypassing DifDvAudioDecoder::decode,
                // which now resamples 32 kHz up to 1920/frame) so this checks
                // the 12-bit unshuffle/companding step in isolation, exactly
                // where ffmpeg's oracle operates.
                let standard = VideoStandard::Pal;
                let params = standard_audio_params(standard);
                let as_pack = find_as_pack(frame.as_bytes(), standard, &params)
                    .unwrap_or_else(|| panic!("frame {n} must carry a valid AS pack"));
                assert_eq!(as_pack.sample_count, SAMPLE_COUNT, "frame {n}");

                let native = decode_12bit(frame.as_bytes(), standard, &params, as_pack.sample_count);
                assert!(native.iter().any(|&s| s != 0), "frame {n}");

                // Companding is lossy (both this decoder and ffmpeg expand
                // the same 12-bit codes, but the codes themselves came from
                // this module's own nearest-match compressor) — exact
                // code-for-code agreement, not sample-exact audio, is the
                // bar here; the round-trip test above covers the curve
                // itself.
                assert_eq!(
                    &native, expected,
                    "frame {n} must decode the same 12-bit codes ffmpeg's independent reader does",
                );
            }
        }

        #[test]
        fn handmade_12bit_fixture_resamples_to_1920_samples_of_roughly_1khz() {
            let frame = DvFrame::new(HANDMADE_12BIT_DV[..PAL_FRAME_BYTES].to_vec());

            let audio = DifDvAudioDecoder.decode(&frame);

            assert_eq!(audio.frame_count(), 1920);
            assert!(!audio.is_silent());

            let left: Vec<i16> = audio.samples.iter().step_by(2).copied().collect();
            let crossings = left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
            let estimated_hz = crossings as f64 / 2.0 * 48_000.0 / 1920.0;
            assert!(
                (900.0..=1100.0).contains(&estimated_hz),
                "resampled tone should stay near 1 kHz, estimated {estimated_hz} Hz",
            );
        }
    }
}
