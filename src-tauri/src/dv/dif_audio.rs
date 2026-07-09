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
//! `0x8000` is the format's "invalid sample" marker — real tape dropouts
//! produce runs of these — and is concealed by [`conceal_errors`] rather than
//! decoded at its literal (very loud) value or left as a click to silence:
//! each invalid slot repeats the temporally previous sample *for that
//! channel* (the shuffle means that is not simply slot-1 — see
//! [`conceal_errors`]), matching libdv's `dv_audio.c` and IEC 61834-2's
//! intent. A first-slot error with nothing earlier to repeat from is repaired
//! from the next valid sample instead; an entirely invalid frame is silence.
//!
//! ## 12-bit nonlinear samples (32 kHz, 2 stereo pairs)
//!
//! Three bytes carry two 12-bit samples (`lc`, `rc`); [`expand_12_to_16`] is
//! ffmpeg/libdv's companding curve, expanding a signed 12-bit magnitude to a
//! 16-bit linear one. The value `0x800` is this mode's invalid-sample marker,
//! concealed the same way as 16-bit's `0x8000` (see above, [`conceal_errors`]).
//! The frame's first half of DIF sequences carries the first stereo pair
//! (mapped to L/R here), the second half a second pair this decoder drops —
//! matching this codebase's stereo-only [`crate::dv::audio::AudioFrame`].
//!
//! ## Resampling
//!
//! 44.1 kHz and 32 kHz frames are linearly resampled per frame to
//! `standard.audio_samples_per_frame()` at 48 kHz ([`resample_stereo_linear`])
//! using a continuous-rate mapping (`pos = i * in_frames / out_frames`) so
//! successive per-frame calls keep uniform sample spacing across the
//! boundary between them — an endpoint-stretching mapping (`i * (in_frames-1)
//! / (out_frames-1)`) looks right in isolation but rescales each frame to fit
//! its own endpoints exactly, warping every frame by about one sample and
//! producing a periodic discontinuity at the video frame rate (audible as
//! ~25 Hz roughness). Locked-audio PAL is a constant 1920 samples/frame;
//! NTSC's per-frame count is read from the AS pack rather than assumed, so an
//! unlocked NTSC stream's natural jitter (~1580-1620) passes through as the
//! returned frame's length.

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
        // Continuous-rate mapping: pos's slope (in_frames / out_frames) is
        // the true rate ratio everywhere, so this frame's sample spacing
        // lines up with the next frame's at the boundary (module doc) —
        // unlike mapping output i onto the input's [0, in_frames-1] span
        // (which forces both endpoints to line up exactly per frame, at the
        // cost of a slightly wrong, frame-dependent effective rate). idx1
        // clamps to the last input frame so the tail holds rather than
        // overshoots.
        let pos = i as f64 * in_frames as f64 / out_frames as f64;
        let idx0 = (pos.floor() as usize).min(in_frames - 1);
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

/// Repairs the sample-slots `invalid` flags, in place, by repeating each
/// invalid slot's temporally previous sample *for the same channel*. Samples
/// are laid out interleaved stereo (module doc: L even slots, R odd slots),
/// so "previous" for a given channel is `slot - AUDIO_CHANNELS`, not
/// `slot - 1` — a real tape's error bursts land irregularly across the
/// shuffle, so a naive "previous decoded value" would often repeat the wrong
/// channel or a temporally unrelated sample. A leading run with no earlier
/// valid sample repairs from the first valid sample instead (repeating
/// backward); a channel with no valid sample anywhere in the frame is left
/// silent. This decoder is stateless across frames, so a first-slot error
/// right at a frame boundary can still click after concealment (there is no
/// carried-over "previous frame" to repair from) — accepted as a rare edge
/// case rather than adding cross-frame state for it.
fn conceal_errors(samples: &mut [i16], invalid: &[bool], sample_count: usize) {
    for ch in 0..AUDIO_CHANNELS {
        let first_valid_slot = (0..sample_count)
            .map(|n| n * AUDIO_CHANNELS + ch)
            .find(|&slot| !invalid[slot]);

        let mut last_valid: Option<i16> = None;
        for n in 0..sample_count {
            let slot = n * AUDIO_CHANNELS + ch;
            if invalid[slot] {
                // Falls back to the first valid sample in this channel when
                // there is no earlier one yet (a leading invalid run); stays
                // silent (the slot's initialized 0) when there is no valid
                // sample anywhere in the channel.
                if let Some(v) = last_valid.or_else(|| first_valid_slot.map(|s| samples[s])) {
                    samples[slot] = v;
                }
            } else {
                last_valid = Some(samples[slot]);
            }
        }
    }
}

/// Decodes one frame's worth of 12-bit-nonlinear audio (32 kHz, 2 stereo
/// pairs): 3 bytes carry 2 companded 12-bit samples (`lc`, `rc`), expanded to
/// 16-bit linear by [`expand_12_to_16`]. Only the frame's first stereo pair —
/// DIF sequences `0..dif_sequences/2`, mapped L = channel 1, R = channel 2 —
/// is decoded; the second pair (the second half of the sequences) is dropped,
/// matching this codebase's stereo-only [`AudioFrame`]. The wire value
/// `0x800` is this mode's invalid-sample marker, concealed by
/// [`conceal_errors`] like the 16-bit path's `0x8000`.
fn decode_12bit(
    bytes: &[u8],
    standard: VideoStandard,
    params: &StandardAudioParams,
    sample_count: usize,
) -> Vec<i16> {
    let mut samples = vec![0i16; sample_count * AUDIO_CHANNELS];
    let mut invalid = vec![false; samples.len()];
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

                let l_slot = params.shuffle[seq][j] as usize + k * params.audio_stride;
                let r_slot = params.shuffle[seq + half_ch][j] as usize + k * params.audio_stride;
                if l_slot * 2 < valid_bytes {
                    if lc12 == 0x800 {
                        invalid[l_slot] = true; // DV's invalid/error-sample marker; repaired below.
                    } else {
                        samples[l_slot] = expand_12_to_16(lc12);
                    }
                }
                if r_slot * 2 < valid_bytes {
                    if rc12 == 0x800 {
                        invalid[r_slot] = true;
                    } else {
                        samples[r_slot] = expand_12_to_16(rc12);
                    }
                }
            }
        }
    }
    conceal_errors(&mut samples, &invalid, sample_count);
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
    let mut invalid = vec![false; samples.len()];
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
                if sample == i16::MIN {
                    invalid[slot] = true; // DV's invalid/error-sample marker (wire value 0x8000); repaired below.
                } else {
                    samples[slot] = sample;
                }
            }
        }
    }
    conceal_errors(&mut samples, &invalid, sample_count);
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
        ///
        /// `error_slots` names output sample-slots (in the same flat,
        /// `l_slot`/`r_slot` numbering [`decode_12bit`] itself produces) to
        /// write as the format's 12-bit invalid-sample marker (`0x800`)
        /// instead of the tone — so error-concealment tests can plant one at
        /// an exact, known position. Empty for a clean fixture.
        pub(super) fn encode_clip(frames: usize, freq_hz: f64, peak: f64, error_slots: &[usize]) -> Vec<u8> {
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
                                let lc = if error_slots.contains(&l_slot) {
                                    0x800
                                } else {
                                    compress_16_to_12(l)
                                };
                                let rc = if error_slots.contains(&r_slot) {
                                    0x800
                                } else {
                                    compress_16_to_12(r)
                                };
                                (lc, rc)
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
            let clip = encode_clip(3, 1000.0, 16_000.0, &[]);

            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/handmade-pal-tone1k-32k12.dv");
            std::fs::write(path, &clip).expect("write handmade 12-bit fixture");
        }

        #[test]
        fn a_generated_frame_round_trips_through_this_modules_own_12bit_decoder() {
            let clip = encode_clip(1, 1000.0, 16_000.0, &[]);
            let frame = DvFrame::new(clip);

            let audio = DifDvAudioDecoder.decode(&frame);

            assert_eq!(audio.frame_count(), 1920, "32 kHz resamples up to the PAL 48 kHz slot count");
            assert!(!audio.is_silent());
        }

        /// Issue #29 (audio half), defect 1: a mid-tone 12-bit error marker
        /// (wire value `0x800`) must be concealed by repeating the
        /// temporally previous sample for that channel, not decoded to a
        /// literal loud value or clicked to zero. `100` and its predecessor
        /// `98` are both L-channel output slots [`decode_12bit`] actually
        /// produces (`AUDIO_SHUFFLE_625` row 2 col 8, and row 0 col 5,
        /// respectively, both at `k=0`) — chosen so this test does not depend
        /// on this generator's own `tone.get(slot)` indexing quirk applying
        /// past slot `SAMPLE_COUNT`.
        #[test]
        fn a_mid_tone_error_marker_is_concealed_from_its_predecessor_not_zeroed() {
            let error_slot = 100;
            let predecessor_slot = 98;
            let clip = encode_clip(1, 1000.0, 16_000.0, &[error_slot]);
            let frame = DvFrame::new(clip);
            let standard = VideoStandard::Pal;
            let params = standard_audio_params(standard);
            let as_pack = find_as_pack(frame.as_bytes(), standard, &params).expect("valid AS pack");
            let native = decode_12bit(frame.as_bytes(), standard, &params, as_pack.sample_count);

            assert_ne!(native[predecessor_slot], 0, "test needs a non-zero predecessor to be meaningful");
            assert_eq!(
                native[error_slot], native[predecessor_slot],
                "the marked 12-bit sample must repeat its predecessor exactly, not click to zero",
            );
        }

        #[test]
        fn the_first_slot_invalid_is_repaired_forward_from_the_next_valid_sample() {
            // Slot 0 (row 0 col 0, k=0) and slot 2 (row 2 col 3, k=0) are
            // both real L-channel output positions this generator produces.
            let clip = encode_clip(1, 1000.0, 16_000.0, &[0]);
            let frame = DvFrame::new(clip);
            let standard = VideoStandard::Pal;
            let params = standard_audio_params(standard);
            let as_pack = find_as_pack(frame.as_bytes(), standard, &params).expect("valid AS pack");
            let native = decode_12bit(frame.as_bytes(), standard, &params, as_pack.sample_count);

            assert_eq!(
                native[0], native[2],
                "a first-slot error with nothing earlier to repeat repairs from the next valid sample",
            );
        }

        #[test]
        fn an_entirely_invalid_frame_conceals_to_silence() {
            let all_slots: Vec<usize> = (0..SAMPLE_COUNT * AUDIO_CHANNELS).collect();
            let clip = encode_clip(1, 1000.0, 16_000.0, &all_slots);
            let frame = DvFrame::new(clip);

            let audio = DifDvAudioDecoder.decode(&frame);

            assert!(audio.is_silent(), "no valid 12-bit sample anywhere in the frame conceals to silence");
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

    /// Issue #29 (audio half), defect 1: [`conceal_errors`] in isolation,
    /// independent of either quantization mode's wire framing.
    mod conceal_errors_unit {
        use super::*;

        #[test]
        fn repeats_the_previous_valid_sample_for_the_same_channel() {
            // 4 interleaved stereo sample-frames; L slots 0,2,4,6 = 10,20,?,40
            // (frame 2's L is the error), R slots 1,3,5,7 = 100,200,?,400
            // (frame 2's R is the error too) — a same-instant L+R dropout.
            let mut samples = vec![10, 100, 20, 200, 0, 0, 40, 400];
            let invalid = vec![false, false, false, false, true, true, false, false];

            conceal_errors(&mut samples, &invalid, 4);

            assert_eq!(samples, vec![10, 100, 20, 200, 20, 200, 40, 400]);
        }

        #[test]
        fn repeats_across_a_multi_sample_burst() {
            // Interleaved stereo, 5 sample-frames: L (even slots) carries a
            // 3-sample error burst at frames 1-3; R (odd slots) stays valid
            // throughout, and must be untouched by L's repair.
            let mut samples = vec![10, 100, 0, 200, 0, 300, 0, 400, 40, 500];
            let invalid = vec![false, false, true, false, true, false, true, false, false, false];

            conceal_errors(&mut samples, &invalid, 5);

            assert_eq!(
                samples,
                vec![10, 100, 10, 200, 10, 300, 10, 400, 40, 500],
                "a whole error burst repeats the last good sample, and the other channel is untouched",
            );
        }

        #[test]
        fn repairs_a_leading_invalid_slot_from_the_next_valid_sample() {
            let mut samples = vec![0, 0, 20, 200, 30, 300];
            let invalid = vec![true, true, false, false, false, false];

            conceal_errors(&mut samples, &invalid, 3);

            assert_eq!(samples, vec![20, 200, 20, 200, 30, 300], "no earlier sample to repeat, so it repairs forward");
        }

        #[test]
        fn leaves_an_entirely_invalid_channel_silent() {
            let mut samples = vec![0, 0, 0, 0, 0, 0];
            let invalid = vec![true, true, true, true, true, true];

            conceal_errors(&mut samples, &invalid, 3);

            assert_eq!(samples, vec![0, 0, 0, 0, 0, 0]);
        }
    }

    /// Issue #29 (audio half), defect 1: end-to-end error-marker concealment
    /// through the real 16-bit decode path (16-bit's DIF layout is simpler
    /// than 12-bit's — no companding, no dropped second stereo pair — so this
    /// exercises [`conceal_errors`] via the frame/shuffle/unshuffle machinery
    /// directly rather than duplicating [`handmade_12bit`]'s setup).
    mod handmade_16bit {
        use super::*;
        use crate::dv::synth::HEADER_SECTION_ID;
        use crate::dv::{DSF_BYTE_OFFSET, DSF_PAL_BIT, PAL_FRAME_BYTES};

        /// PAL locked 48 kHz sample count per frame (`audio_min_samples[0]`
        /// 1896 + AF SIZE 24).
        const SAMPLE_COUNT: usize = 1920;
        const FREQ_INDEX_48K: usize = 0;

        /// Test-support 16-bit encoder: unlike 12-bit, ffmpeg *can* encode
        /// plain 16-bit/48 kHz DV audio (see `reference_fixtures` above), but
        /// not with a deliberately placed error marker (wire value `0x8000`)
        /// mid-tone — exactly what concealment tests need. Builds one PAL DV
        /// frame directly from caller-supplied per-channel sample arrays
        /// (`left`/`right`, each `SAMPLE_COUNT` samples in temporal order),
        /// mirroring [`handmade_12bit::encode_clip`]'s skeleton/AAUX-pack
        /// setup but writing straight 16-bit samples per the module doc's
        /// shuffle instead of companded 12-bit codes.
        fn encode_frame(left: &[i16], right: &[i16]) -> Vec<u8> {
            assert_eq!(left.len(), SAMPLE_COUNT);
            assert_eq!(right.len(), SAMPLE_COUNT);
            let standard = VideoStandard::Pal;
            let params = standard_audio_params(standard);
            let af_size = (SAMPLE_COUNT - params.audio_min_samples[FREQ_INDEX_48K]) as u8;

            let mut bytes = vec![0u8; PAL_FRAME_BYTES];
            for seq in 0..standard.dif_sequences() {
                let seq_start = seq * SEQUENCE_BYTES;
                bytes[seq_start] = HEADER_SECTION_ID;
                bytes[seq_start + 1] = 0x07;
                bytes[seq_start + DSF_BYTE_OFFSET] = DSF_PAL_BIT | 0x3f;
            }

            let half_ch = standard.dif_sequences() / 2;
            for seq in 0..standard.dif_sequences() {
                let seq_start = seq * SEQUENCE_BYTES;
                let is_l = seq < half_ch;
                for (j, &block_pos) in AUDIO_BLOCK_POSITIONS.iter().enumerate() {
                    let block_start = seq_start + block_pos * DIF_BLOCK_BYTES;
                    let pack_start = block_start + AUDIO_BLOCK_ID_BYTES;

                    bytes[pack_start] = AAUX_AS_PACK_HEADER;
                    bytes[pack_start + 1] = (1 << 7) | (1 << 6) | af_size;
                    bytes[pack_start + 2] = 0;
                    bytes[pack_start + 3] = (1 << 7) | (1 << 6) | (1 << 5); // dsf=1 (PAL), stype=0 (2ch)
                    bytes[pack_start + 4] = (1 << 7) | ((FREQ_INDEX_48K as u8) << 3) | QUANT_16BIT_LINEAR;

                    let data_start = block_start + AUDIO_DATA_OFFSET;
                    for (k, d) in (0..AUDIO_DATA_BYTES).step_by(2).enumerate() {
                        let slot = params.shuffle[seq][j] as usize + k * params.audio_stride;
                        // L rows' shuffle entries are even output slots, R
                        // rows' their L counterpart + 1 (module doc) — divide
                        // back down to a plain temporal per-channel index
                        // into `left`/`right`.
                        let sample = if is_l {
                            left.get(slot / 2).copied().unwrap_or(0)
                        } else {
                            right.get((slot - 1) / 2).copied().unwrap_or(0)
                        };
                        let i = data_start + d;
                        let be = sample.to_be_bytes();
                        bytes[i] = be[0];
                        bytes[i + 1] = be[1];
                    }
                }
            }
            bytes
        }

        /// A 1 kHz/16000-peak sine, `SAMPLE_COUNT` samples at 48 kHz.
        fn tone() -> Vec<i16> {
            (0..SAMPLE_COUNT)
                .map(|n| {
                    let t = n as f64 / 48_000.0;
                    (16_000.0 * (std::f64::consts::TAU * 1000.0 * t).sin()).round() as i16
                })
                .collect()
        }

        #[test]
        fn a_mid_tone_error_marker_is_concealed_from_its_predecessor_not_zeroed() {
            let mut left = tone();
            let right = tone();
            assert_ne!(left[499], 0, "test needs a non-zero predecessor to be meaningful");
            left[500] = i16::MIN; // the wire's invalid-sample marker (0x8000).

            let frame = DvFrame::new(encode_frame(&left, &right));
            let audio = DifDvAudioDecoder.decode(&frame);

            assert_eq!(audio.frame_count(), SAMPLE_COUNT, "48 kHz needs no resampling");
            let decoded_left: Vec<i16> = audio.samples.iter().step_by(2).copied().collect();
            assert_eq!(
                decoded_left[500], left[499],
                "the marked sample must repeat its predecessor exactly, not click to zero",
            );
            assert_eq!(decoded_left[499], left[499], "the predecessor itself decodes untouched");
        }

        #[test]
        fn a_burst_of_consecutive_error_markers_all_repeat_the_last_good_sample() {
            let mut left = tone();
            let right = tone();
            assert_ne!(left[699], 0, "test needs a non-zero predecessor to be meaningful");
            for n in 700..705 {
                left[n] = i16::MIN;
            }

            let frame = DvFrame::new(encode_frame(&left, &right));
            let audio = DifDvAudioDecoder.decode(&frame);

            let decoded_left: Vec<i16> = audio.samples.iter().step_by(2).copied().collect();
            for n in 700..705 {
                assert_eq!(
                    decoded_left[n], left[699],
                    "sample {n} in the error burst must hold the last good sample, not dip toward zero",
                );
            }
        }

        #[test]
        fn the_first_sample_invalid_is_repaired_forward_from_the_next_valid_sample() {
            let mut left = tone();
            let right = tone();
            assert_ne!(left[1], 0, "test needs a non-zero next sample to be meaningful");
            left[0] = i16::MIN;

            let frame = DvFrame::new(encode_frame(&left, &right));
            let audio = DifDvAudioDecoder.decode(&frame);

            let decoded_left: Vec<i16> = audio.samples.iter().step_by(2).copied().collect();
            assert_eq!(
                decoded_left[0], left[1],
                "a first-slot error with no earlier valid sample repairs from the next valid one",
            );
        }

        #[test]
        fn an_entirely_invalid_frame_decodes_to_silence() {
            let left = vec![i16::MIN; SAMPLE_COUNT];
            let right = vec![i16::MIN; SAMPLE_COUNT];

            let frame = DvFrame::new(encode_frame(&left, &right));
            let audio = DifDvAudioDecoder.decode(&frame);

            assert!(audio.is_silent(), "no valid sample anywhere in the frame conceals to silence");
        }
    }

    /// Issue #29 (audio half), defect 2: [`resample_stereo_linear`]'s
    /// continuous-rate mapping must keep uniform sample spacing across the
    /// boundary between two per-frame calls — the real decode path's actual
    /// usage pattern (once per video frame, never the whole clip at once).
    mod resample_phase_continuity {
        use super::*;

        /// `n` interleaved-stereo samples (both channels carrying the same
        /// tone) of a continuous sine, starting at global sample index
        /// `start` — so two consecutive frames of one longer, continuous
        /// tone are built by calling this twice with `start` and `start + n`.
        fn sine_stereo(start: usize, n: usize, freq_hz: f64, fs_hz: f64, peak: f64) -> Vec<i16> {
            let mut out = Vec::with_capacity(n * AUDIO_CHANNELS);
            for i in 0..n {
                let t = (start + i) as f64 / fs_hz;
                let s = (peak * (std::f64::consts::TAU * freq_hz * t).sin()).round() as i16;
                out.push(s);
                out.push(s);
            }
            out
        }

        /// Root-mean-square error of `actual` against the continuous sine
        /// sampled directly at `fs_out` — the metric this test actually
        /// checks. A literal adjacent-sample "step" bound turns out not to
        /// discriminate the two mappings *at all*: both map output index
        /// `out_frames - 1` to input position exactly `in_frames - 1` by
        /// construction (the endpoint map by definition; the continuous-rate
        /// map because `(out_frames-1) * in_frames / out_frames` always
        /// lands in the final unit interval before `in_frames`, so `idx1`
        /// clamps and the leftover fraction is discarded either way) — so
        /// the single sample right at a frame boundary, and the step into
        /// it, are provably identical between the two implementations, and
        /// checking only that misses the bug entirely (verified empirically
        /// before writing this test). The actual defect shows up as
        /// *elevated error throughout the back half of each frame* (the
        /// endpoint map's compressed rate has to visibly "catch up" to hit
        /// its forced endpoint), which RMS-over-the-whole-signal captures
        /// and a single worst-sample check does not.
        fn rms_error_vs_ideal_sine(actual: &[i16], freq_hz: f64, fs_out: f64, peak: f64) -> f64 {
            let sum_sq: f64 = actual
                .iter()
                .enumerate()
                .map(|(i, &s)| {
                    let t = i as f64 / fs_out;
                    let ideal = (peak * (std::f64::consts::TAU * freq_hz * t).sin()).round();
                    (s as f64 - ideal).powi(2)
                })
                .sum();
            (sum_sq / actual.len() as f64).sqrt()
        }

        #[test]
        fn resampling_two_consecutive_frames_stays_close_to_the_continuous_tone() {
            // A 32 kHz-like ratio (3:2) scaled down for a fast test.
            let in_frames = 320;
            let out_frames = 480;
            let freq_hz = 300.0;
            let fs_in = 32_000.0;
            let fs_out = 48_000.0;
            let peak = 16_000.0;

            let chunk1 = sine_stereo(0, in_frames, freq_hz, fs_in, peak);
            let chunk2 = sine_stereo(in_frames, in_frames, freq_hz, fs_in, peak);

            let out1 = resample_stereo_linear(&chunk1, in_frames, out_frames);
            let out2 = resample_stereo_linear(&chunk2, in_frames, out_frames);

            let left: Vec<i16> =
                out1.iter().step_by(2).chain(out2.iter().step_by(2)).copied().collect();

            // With the old endpoint-stretching map this RMS is ~128 (each
            // frame's compressed rate has to catch up to its forced
            // endpoint); the continuous-rate map keeps it ~15 — comfortably
            // under a threshold picked well below the old mapping's error
            // and well above the new mapping's (values derived empirically,
            // see the doc above).
            let rms = rms_error_vs_ideal_sine(&left, freq_hz, fs_out, peak);
            assert!(
                rms < 50.0,
                "resampled output's RMS error against the continuous tone is {rms}, \
                 consistent with a frame-boundary phase warp (the old endpoint-stretching \
                 mapping scores ~128 here; the continuous-rate mapping ~15)",
            );
        }

        #[test]
        fn a_single_input_frame_still_repeats_when_resampled() {
            let out = resample_stereo_linear(&[5, -5], 1, 4);
            assert_eq!(out, vec![5, -5, 5, -5, 5, -5, 5, -5]);
        }

        #[test]
        fn the_final_output_frames_hold_the_last_input_value() {
            let samples = [1, 2, 3, 4, 5, 6]; // 3 stereo frames.
            let out = resample_stereo_linear(&samples, 3, 10);
            assert_eq!(
                &out[out.len() - 2..],
                &[5, 6],
                "the tail must hold, not overshoot past the last input frame",
            );
        }

        #[test]
        fn continuous_rate_mapping_anchors_the_first_output_frame() {
            let samples = [10, -10, 20, -20, 30, -30];
            let out = resample_stereo_linear(&samples, 3, 6);
            assert_eq!(&out[..2], &[10, -10], "output must start at the first input frame");
        }
    }
}
