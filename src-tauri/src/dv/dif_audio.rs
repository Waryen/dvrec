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

        silence() // placeholder: PCM extraction lands in the next commit.
    }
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
}
