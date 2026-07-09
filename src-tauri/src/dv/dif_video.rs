//! Real DV video decoding (issue #27): [`DifDvVideoDecoder`] decodes a raw DV
//! frame's video DIF blocks (VLC + IDCT, IEC 61834 consumer DV) into an
//! [`RgbImage`], the full-fidelity `DvDecoder` behind ADR-0007/0008's seam
//! that [`crate::dv::decoder::MinimalDvDecoder`] stands in for today.
//! Undecodable input (wrong length, a torn frame, a synthetic fixture)
//! decodes to black at the standard's geometry, and any per-block bitstream
//! error degrades that one block locally rather than corrupting the rest of
//! the picture or panicking — matching [`crate::dv::dif_audio`]'s "quiet,
//! never noisy" philosophy for its audio counterpart.
//!
//! ## Scope
//!
//! Only IEC 61834 consumer DV25 is supported: PAL 4:2:0 (12 DIF sequences,
//! `yuv420p`) and NTSC 4:1:1 (10 DIF sequences, `yuv411p`). DVCPRO (PAL
//! 4:1:1), DVCPRO50, and DVCPRO HD are out of scope; nothing in this module
//! detects them specially, so a frame declaring one decodes with consumer-DV
//! assumptions and produces a wrong (not a crashing) picture — acceptable
//! since [`VideoStandard`] itself only models the two consumer standards.
//!
//! ## Sources
//!
//! The DIF/macroblock layout is IEC 61834-2. The DCT-specific tables (the
//! run/level VLC, the zigzag scans, the quantization step/weight tables) are
//! *data* defined by that standard; this module transcribes them from
//! ffmpeg's independent implementation — `libavcodec/dvdata.c` (the VLC and
//! zigzag248 tables; the `(bits, len, run, level)` form used here matches
//! ffmpeg's own pre-refactor `ff_dv_vlc_bits` table, still numerically
//! identical to the current tables plus one relocated entry), `dvdec.c` (the
//! quantization shift/weight tables and the DC/AC bitstream layout), and the
//! historical `dv.c` (`dv_calc_mb_coordinates`, the macroblock/superblock
//! shuffle) — rather than guessed once, so it is cross-checked against a
//! second independent decoder the same way [`crate::dv::dif_audio`] is.
//!
//! ## DIF block walking
//!
//! Each of a frame's `standard.dif_sequences()` 150-block DIF sequences opens
//! with a header block, 2 SUBCODE blocks, 3 VAUX blocks, then interleaves 9
//! audio DIF blocks among the remaining 135 video blocks exactly as
//! [`crate::dv::dif_audio`] documents (one audio block, then 15 video
//! blocks, repeated 9x). Concatenating a sequence's 135 video blocks in
//! order yields 27 video segments of 5 macroblocks each (5 × 80 = 400
//! bytes/segment).
//!
//! ## Macroblock layout
//!
//! Each 80-byte macroblock is a 3-byte block ID, a 4th byte packing STA
//! (upper nibble, error-concealment status this decoder ignores) and QNO
//! (lower nibble, the macroblock's quantization number), then 76 bytes for 6
//! DCT blocks: 4 luma (Y0-Y3, 14 bytes/112 bits each) and 2 chroma (Cr then
//! Cb, 10 bytes/80 bits each). Each DCT block opens with a 12-bit header (a
//! 9-bit signed DC, a 1-bit `dct_mode` — 0 selects the normal 8×8 IDCT, 1 the
//! field-interleaved "248" 2×4×8 IDCT — and a 2-bit quantization class),
//! then VLC-coded AC run/level pairs scanned in zigzag order until a run
//! overflows the 64-coefficient block (the bitstream's implicit
//! end-of-block, encoded as the special `(run 127, level 0)` 4-bit code).
//!
//! Unused bits spill across three passes, exactly mirroring ffmpeg's
//! `dv_decode_video_segment`: pass 1 resumes nothing (each of a macroblock's
//! 6 blocks reads only its own budget); any block that finishes with bits to
//! spare donates its unread tail to a per-macroblock pool. Pass 2 lets that
//! macroblock's still-unfinished blocks (in the same Y0..Cb order) continue
//! reading from the pool; if every block finishes, the pool's own leftover
//! joins a per-video-segment pool. Pass 3 lets every still-unfinished block
//! in the whole 5-macroblock video segment draw from that pool. A block
//! still incomplete after all three passes keeps whatever coefficients it
//! did decode — a locally degraded block, not a panic.
//!
//! Critically, a VLC codeword can straddle the boundary between a block's
//! own budget and whatever pool it resumes from next: [`BlockState::pending`]
//! carries the handful of bits ffmpeg's `partial_bit_count`/
//! `partial_bit_buffer` represent — peeked but not yet enough to complete a
//! codeword — forward to prefix the next pass's bits for that specific
//! block. Dropping them (treating each pass's leftover as three independent
//! buffers instead of one continuous per-block stream) desyncs every
//! codeword after the first dropped one: decoding still "succeeds" but
//! produces plausible-looking, wrong coefficients — the bug this module's
//! oracle tests exist to catch.
//!
//! ## Dequantization
//!
//! An AC coefficient's raw VLC `level` is scaled by
//! `iweight[pos] << (quant_shift + 1)`, doubled again when the block's
//! quantization class is 3, then rounded via the standard's 14-bit
//! fixed-point shift. `quant_shift` comes from [`QUANT_SHIFTS`] indexed by
//! `QNO + `[`QUANT_OFFSET`]`[class]` (always in 0..22 since QNO is 4 bits and
//! the offsets are at most 6) and the coefficient's zigzag position's
//! *area* (`0..6`, `6..21`, `21..43`, `43..64`); `iweight` is [`IWEIGHT_88`]
//! for the normal IDCT or [`IWEIGHT_248`] for the field-interleaved one. The
//! DC coefficient bypasses this entirely: `dc_9bit * 4 + 1024` is fed
//! straight into the IDCT, which is why this module's IDCT normalization
//! must reproduce ffmpeg's own (`spatial = coefficient / 8` for an all-DC 8×8
//! block) rather than add a separate output level shift.
//!
//! ## Macroblock/superblock placement
//!
//! [`pal_macroblock_xy`]/[`ntsc_macroblock_xy`] port `dv_calc_mb_coordinates`'s
//! `case 720` branches (the only ones consumer DV needs): a DIF-sequence
//! index, video-segment index (0..27), and macroblock index (0..5) map to a
//! macroblock's top-left 8-pixel-unit coordinate via a fixed shuffle table,
//! so that decoding a frame's video segments in bitstream order paints the
//! picture in the scrambled order the format actually stores it in (the
//! "shuffle" that spreads a superblock's macroblocks around the picture for
//! error resilience). PAL's 4:2:0 macroblock is a plain 16×16 (2×2 luma
//! blocks, one 8×8 chroma block each); NTSC's 4:1:1 macroblock is a genuine
//! 32×8-pixel strip — 4 Y blocks side by side in one row — with one 8×8
//! Cr/Cb block covering that same 32-wide area; NTSC's rightmost, narrower
//! superblock column (`mb_x >= 88`, 16 px wide) reverts luma to a plain
//! 16×16 2×2 tile and splits its one chroma
//! block's two 4×8 halves across two row-bands 8 lines apart, exactly
//! mirroring ffmpeg's special-cased last column.
//!
//! ## YCbCr → RGB
//!
//! Chroma is nearest-neighbor upsampled to full resolution, then converted
//! with the standard BT.601 studio-range (16-235/16-240) to full-range RGB
//! matrix — the same conversion ffmpeg applied when producing this module's
//! JPEG oracles from its own YCbCr decode.

use std::sync::OnceLock;

use super::decoder::RgbImage;
use super::synth::{
    DIF_BLOCKS_PER_SEQUENCE, DIF_BLOCK_BYTES, HEADER_SECTION_ID, PAYLOAD_MAGIC_RANGE, SEQUENCE_BYTES,
    SYNTH_MAGIC,
};
use super::{DvDecoder, DvFrame, VideoStandard};

/// Position, within a 150-block DIF sequence, of each of the 9 audio DIF
/// blocks — the same interleave [`crate::dv::dif_audio`] documents in full;
/// duplicated here (rather than shared) because that module keeps it
/// private to its own audio-specific doc comment.
const AUDIO_BLOCK_POSITIONS: [usize; 9] = [6, 22, 38, 54, 70, 86, 102, 118, 134];

/// Whether a DIF sequence's block at `pos` carries video (not header,
/// SUBCODE, VAUX, or audio).
fn is_video_block_position(pos: usize) -> bool {
    pos > 5 && !AUDIO_BLOCK_POSITIONS.contains(&pos)
}

/// Video segments per DIF sequence (135 video blocks / 5 macroblocks).
const VIDEO_SEGMENTS_PER_SEQUENCE: usize = 27;
/// Macroblocks per video segment.
const MACROBLOCKS_PER_SEGMENT: usize = 5;
/// Bytes of one macroblock (1 header/QNO word of 4 bytes + 76 bytes of DCT
/// data): also one video DIF block's full length.
const MACROBLOCK_BYTES: usize = DIF_BLOCK_BYTES;
/// Bytes of a macroblock's ID + STA/QNO header, ahead of the 6 DCT blocks.
const MACROBLOCK_HEADER_BYTES: usize = 4;
/// Byte offset of each of a macroblock's 6 DCT blocks (Y0-Y3, Cr, Cb) within
/// its 76-byte payload.
const BLOCK_BYTE_OFFSETS: [usize; 6] = [0, 14, 28, 42, 56, 66];
/// Byte length of each of those 6 DCT blocks: luma gets 14 bytes (112 bits),
/// chroma 10 (80 bits) — `block_sizes_dv2550` truncated to `bpm = 6`.
const BLOCK_BYTE_LENS: [usize; 6] = [14, 14, 14, 14, 10, 10];
/// Bits of a DCT block's own header: 9-bit signed DC, 1-bit `dct_mode`,
/// 2-bit quantization class.
const BLOCK_HEADER_BITS: usize = 12;

// ---------------------------------------------------------------------
// Zigzag scan tables (ffmpeg `mathtables.c`'s `ff_zigzag_direct` and
// `dvdata.c`'s `ff_dv_zigzag248_direct`).
// ---------------------------------------------------------------------

/// Standard 8×8 zigzag scan, used for `dct_mode == 0` blocks.
const ZIGZAG_8X8: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// The DV-specific "248" zigzag scan for field-interleaved (`dct_mode == 1`)
/// blocks: unlike the standard's own description, ffmpeg's version
/// interleaves the two fields' coefficients into one 64-slot array. The
/// natural row pairs this produces (0/1, 2/3, 4/5, 6/7) are *not* each
/// field's own 4×8 DCT coefficients sitting side by side — [`idct_248`]
/// spells out the row-pair sum/difference butterfly actually needed to
/// recover them.
const ZIGZAG_248: [u8; 64] = [
    0, 8, 1, 9, 16, 24, 2, 10, 17, 25, 32, 40, 48, 56, 33, 41, 18, 26, 3, 11, 4, 12, 19, 27, 34, 42,
    49, 57, 50, 58, 35, 43, 20, 28, 5, 13, 6, 14, 21, 29, 36, 44, 51, 59, 52, 60, 37, 45, 22, 30, 7,
    15, 23, 31, 38, 46, 53, 61, 54, 62, 39, 47, 55, 63,
];

// ---------------------------------------------------------------------
// Quantization tables (ffmpeg `dvdec.c`).
// ---------------------------------------------------------------------

/// Per-QNO-row (0..22), per-area (0..4) dequantization shift.
#[rustfmt::skip]
const QUANT_SHIFTS: [[u8; 4]; 22] = [
    [3, 3, 4, 4], [3, 3, 4, 4], [2, 3, 3, 4], [2, 3, 3, 4],
    [2, 2, 3, 3], [2, 2, 3, 3], [1, 2, 2, 3], [1, 2, 2, 3],
    [1, 1, 2, 2], [1, 1, 2, 2], [0, 1, 1, 2], [0, 1, 1, 2],
    [0, 0, 1, 1], [0, 0, 1, 1], [0, 0, 0, 1], [0, 0, 0, 0],
    [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0],
    [0, 0, 0, 0], [0, 0, 0, 0],
];

/// Per-quantization-class row offset added to the block's QNO before
/// indexing [`QUANT_SHIFTS`].
const QUANT_OFFSET: [u8; 4] = [6, 3, 0, 1];

/// Upper (exclusive) zigzag-position bound of each of the 4 dequantization
/// areas: area 0 is positions `0..6`, area 1 `6..21`, area 2 `21..43`, area 3
/// `43..64`.
const QUANT_AREA_BOUNDS: [usize; 4] = [6, 21, 43, 64];

fn area_of(pos: usize) -> usize {
    QUANT_AREA_BOUNDS.iter().position(|&bound| pos < bound).unwrap_or(3)
}

/// Inverse-quantization weights (14-bit fixed point) for the normal 8×8 IDCT,
/// indexed by zigzag position.
#[rustfmt::skip]
const IWEIGHT_88: [u16; 64] = [
    32768, 16705, 16705, 17734, 17032, 17734, 18205, 18081,
    18081, 18205, 18725, 18562, 19195, 18562, 18725, 19266,
    19091, 19705, 19705, 19091, 19266, 21407, 19643, 20267,
    20228, 20267, 19643, 21407, 22725, 21826, 20853, 20806,
    20806, 20853, 21826, 22725, 23170, 23170, 21407, 21400,
    21407, 23170, 23170, 24598, 23786, 22018, 22018, 23786,
    24598, 25251, 24465, 22654, 24465, 25251, 25972, 25172,
    25172, 25972, 26722, 27969, 26722, 29692, 29692, 31521,
];

/// Same as [`IWEIGHT_88`] for the field-interleaved "248" IDCT.
#[rustfmt::skip]
const IWEIGHT_248: [u16; 64] = [
    32768, 16384, 16705, 16705, 17734, 17734, 17734, 17734,
    18081, 18081, 18725, 18725, 21407, 21407, 19091, 19091,
    19195, 19195, 18205, 18205, 18725, 18725, 19705, 19705,
    20267, 20267, 21826, 21826, 23170, 23170, 20806, 20806,
    20267, 20267, 19266, 19266, 21407, 21407, 20853, 20853,
    21400, 21400, 23786, 23786, 24465, 24465, 22018, 22018,
    23170, 23170, 22725, 22725, 24598, 24598, 24465, 24465,
    25172, 25172, 27969, 27969, 25972, 25972, 29692, 29692,
];

/// Dequantizes one AC coefficient at zigzag `pos` (never 0, the DC slot):
/// `level * (iweight[pos] << (shift + 1))`, doubled again for class 3,
/// rounded via the standard's 14-bit fixed point shift.
fn dequantize(level: i32, dct_mode: u8, class1: u8, qno: u8, pos: usize) -> i32 {
    let row = (qno as usize + QUANT_OFFSET[class1 as usize] as usize).min(QUANT_SHIFTS.len() - 1);
    let shift = QUANT_SHIFTS[row][area_of(pos)] as i64;
    let iweight = if dct_mode == 0 { IWEIGHT_88[pos] } else { IWEIGHT_248[pos] } as i64;
    let mut factor = iweight << (shift + 1);
    if class1 == 3 {
        factor *= 2;
    }
    (((level as i64) * factor + (1 << 13)) >> 14) as i32
}

// ---------------------------------------------------------------------
// Run/level VLC table (ffmpeg `dvdata.c`'s `ff_dv_vlc_bits`/`_len`/`_run`/
// `_level`, IEC 61834-2's Table). Each entry is `(bits, len, run, level)`;
// a nonzero `level` gets a sign bit appended (0 = positive, 1 = negative),
// widening the code by 1 bit, per the format's own encoding.
// ---------------------------------------------------------------------

#[rustfmt::skip]
const DV_VLC_TABLE: [(u16, u8, u8, u8); 409] = [
    (0,2,0,1), (2,3,0,2), (7,4,1,1), (8,4,0,3),
    (9,4,0,4), (20,5,2,1), (21,5,1,2), (22,5,0,5),
    (23,5,0,6), (48,6,3,1), (49,6,4,1), (50,6,0,7),
    (51,6,0,8), (104,7,5,1), (105,7,6,1), (106,7,2,2),
    (107,7,1,3), (108,7,1,4), (109,7,0,9), (110,7,0,10),
    (111,7,0,11), (224,8,7,1), (225,8,8,1), (226,8,9,1),
    (227,8,10,1), (228,8,3,2), (229,8,4,2), (230,8,2,3),
    (231,8,1,5), (232,8,1,6), (233,8,1,7), (234,8,0,12),
    (235,8,0,13), (236,8,0,14), (237,8,0,15), (238,8,0,16),
    (239,8,0,17), (480,9,11,1), (481,9,12,1), (482,9,13,1),
    (483,9,14,1), (484,9,5,2), (485,9,6,2), (486,9,3,3),
    (487,9,4,3), (488,9,2,4), (489,9,2,5), (490,9,1,8),
    (491,9,0,18), (492,9,0,19), (493,9,0,20), (494,9,0,21),
    (495,9,0,22), (992,10,5,3), (993,10,3,4), (994,10,3,5),
    (995,10,2,6), (996,10,1,9), (997,10,1,10), (998,10,1,11),
    (1998,11,0,0), (1999,11,1,0), (2000,11,6,3), (2001,11,4,4),
    (2002,11,3,6), (2003,11,1,12), (2004,11,1,13), (2005,11,1,14),
    (4012,12,2,0), (4013,12,3,0), (4014,12,4,0), (4015,12,5,0),
    (4016,12,7,2), (4017,12,8,2), (4018,12,9,2), (4019,12,10,2),
    (4020,12,7,3), (4021,12,8,3), (4022,12,4,5), (4023,12,3,7),
    (4024,12,2,7), (4025,12,2,8), (4026,12,2,9), (4027,12,2,10),
    (4028,12,2,11), (4029,12,1,15), (4030,12,1,16), (4031,12,1,17),
    (8064,13,0,0), (8065,13,1,0), (8066,13,2,0), (8067,13,3,0),
    (8068,13,4,0), (8069,13,5,0), (8070,13,6,0), (8071,13,7,0),
    (8072,13,8,0), (8073,13,9,0), (8074,13,10,0), (8075,13,11,0),
    (8076,13,12,0), (8077,13,13,0), (8078,13,14,0), (8079,13,15,0),
    (8080,13,16,0), (8081,13,17,0), (8082,13,18,0), (8083,13,19,0),
    (8084,13,20,0), (8085,13,21,0), (8086,13,22,0), (8087,13,23,0),
    (8088,13,24,0), (8089,13,25,0), (8090,13,26,0), (8091,13,27,0),
    (8092,13,28,0), (8093,13,29,0), (8094,13,30,0), (8095,13,31,0),
    (8096,13,32,0), (8097,13,33,0), (8098,13,34,0), (8099,13,35,0),
    (8100,13,36,0), (8101,13,37,0), (8102,13,38,0), (8103,13,39,0),
    (8104,13,40,0), (8105,13,41,0), (8106,13,42,0), (8107,13,43,0),
    (8108,13,44,0), (8109,13,45,0), (8110,13,46,0), (8111,13,47,0),
    (8112,13,48,0), (8113,13,49,0), (8114,13,50,0), (8115,13,51,0),
    (8116,13,52,0), (8117,13,53,0), (8118,13,54,0), (8119,13,55,0),
    (8120,13,56,0), (8121,13,57,0), (8122,13,58,0), (8123,13,59,0),
    (8124,13,60,0), (8125,13,61,0), (8126,13,62,0), (8127,13,63,0),
    (32512,15,0,0), (32513,15,0,1), (32514,15,0,2), (32515,15,0,3),
    (32516,15,0,4), (32517,15,0,5), (32518,15,0,6), (32519,15,0,7),
    (32520,15,0,8), (32521,15,0,9), (32522,15,0,10), (32523,15,0,11),
    (32524,15,0,12), (32525,15,0,13), (32526,15,0,14), (32527,15,0,15),
    (32528,15,0,16), (32529,15,0,17), (32530,15,0,18), (32531,15,0,19),
    (32532,15,0,20), (32533,15,0,21), (32534,15,0,22), (32535,15,0,23),
    (32536,15,0,24), (32537,15,0,25), (32538,15,0,26), (32539,15,0,27),
    (32540,15,0,28), (32541,15,0,29), (32542,15,0,30), (32543,15,0,31),
    (32544,15,0,32), (32545,15,0,33), (32546,15,0,34), (32547,15,0,35),
    (32548,15,0,36), (32549,15,0,37), (32550,15,0,38), (32551,15,0,39),
    (32552,15,0,40), (32553,15,0,41), (32554,15,0,42), (32555,15,0,43),
    (32556,15,0,44), (32557,15,0,45), (32558,15,0,46), (32559,15,0,47),
    (32560,15,0,48), (32561,15,0,49), (32562,15,0,50), (32563,15,0,51),
    (32564,15,0,52), (32565,15,0,53), (32566,15,0,54), (32567,15,0,55),
    (32568,15,0,56), (32569,15,0,57), (32570,15,0,58), (32571,15,0,59),
    (32572,15,0,60), (32573,15,0,61), (32574,15,0,62), (32575,15,0,63),
    (32576,15,0,64), (32577,15,0,65), (32578,15,0,66), (32579,15,0,67),
    (32580,15,0,68), (32581,15,0,69), (32582,15,0,70), (32583,15,0,71),
    (32584,15,0,72), (32585,15,0,73), (32586,15,0,74), (32587,15,0,75),
    (32588,15,0,76), (32589,15,0,77), (32590,15,0,78), (32591,15,0,79),
    (32592,15,0,80), (32593,15,0,81), (32594,15,0,82), (32595,15,0,83),
    (32596,15,0,84), (32597,15,0,85), (32598,15,0,86), (32599,15,0,87),
    (32600,15,0,88), (32601,15,0,89), (32602,15,0,90), (32603,15,0,91),
    (32604,15,0,92), (32605,15,0,93), (32606,15,0,94), (32607,15,0,95),
    (32608,15,0,96), (32609,15,0,97), (32610,15,0,98), (32611,15,0,99),
    (32612,15,0,100), (32613,15,0,101), (32614,15,0,102), (32615,15,0,103),
    (32616,15,0,104), (32617,15,0,105), (32618,15,0,106), (32619,15,0,107),
    (32620,15,0,108), (32621,15,0,109), (32622,15,0,110), (32623,15,0,111),
    (32624,15,0,112), (32625,15,0,113), (32626,15,0,114), (32627,15,0,115),
    (32628,15,0,116), (32629,15,0,117), (32630,15,0,118), (32631,15,0,119),
    (32632,15,0,120), (32633,15,0,121), (32634,15,0,122), (32635,15,0,123),
    (32636,15,0,124), (32637,15,0,125), (32638,15,0,126), (32639,15,0,127),
    (32640,15,0,128), (32641,15,0,129), (32642,15,0,130), (32643,15,0,131),
    (32644,15,0,132), (32645,15,0,133), (32646,15,0,134), (32647,15,0,135),
    (32648,15,0,136), (32649,15,0,137), (32650,15,0,138), (32651,15,0,139),
    (32652,15,0,140), (32653,15,0,141), (32654,15,0,142), (32655,15,0,143),
    (32656,15,0,144), (32657,15,0,145), (32658,15,0,146), (32659,15,0,147),
    (32660,15,0,148), (32661,15,0,149), (32662,15,0,150), (32663,15,0,151),
    (32664,15,0,152), (32665,15,0,153), (32666,15,0,154), (32667,15,0,155),
    (32668,15,0,156), (32669,15,0,157), (32670,15,0,158), (32671,15,0,159),
    (32672,15,0,160), (32673,15,0,161), (32674,15,0,162), (32675,15,0,163),
    (32676,15,0,164), (32677,15,0,165), (32678,15,0,166), (32679,15,0,167),
    (32680,15,0,168), (32681,15,0,169), (32682,15,0,170), (32683,15,0,171),
    (32684,15,0,172), (32685,15,0,173), (32686,15,0,174), (32687,15,0,175),
    (32688,15,0,176), (32689,15,0,177), (32690,15,0,178), (32691,15,0,179),
    (32692,15,0,180), (32693,15,0,181), (32694,15,0,182), (32695,15,0,183),
    (32696,15,0,184), (32697,15,0,185), (32698,15,0,186), (32699,15,0,187),
    (32700,15,0,188), (32701,15,0,189), (32702,15,0,190), (32703,15,0,191),
    (32704,15,0,192), (32705,15,0,193), (32706,15,0,194), (32707,15,0,195),
    (32708,15,0,196), (32709,15,0,197), (32710,15,0,198), (32711,15,0,199),
    (32712,15,0,200), (32713,15,0,201), (32714,15,0,202), (32715,15,0,203),
    (32716,15,0,204), (32717,15,0,205), (32718,15,0,206), (32719,15,0,207),
    (32720,15,0,208), (32721,15,0,209), (32722,15,0,210), (32723,15,0,211),
    (32724,15,0,212), (32725,15,0,213), (32726,15,0,214), (32727,15,0,215),
    (32728,15,0,216), (32729,15,0,217), (32730,15,0,218), (32731,15,0,219),
    (32732,15,0,220), (32733,15,0,221), (32734,15,0,222), (32735,15,0,223),
    (32736,15,0,224), (32737,15,0,225), (32738,15,0,226), (32739,15,0,227),
    (32740,15,0,228), (32741,15,0,229), (32742,15,0,230), (32743,15,0,231),
    (32744,15,0,232), (32745,15,0,233), (32746,15,0,234), (32747,15,0,235),
    (32748,15,0,236), (32749,15,0,237), (32750,15,0,238), (32751,15,0,239),
    (32752,15,0,240), (32753,15,0,241), (32754,15,0,242), (32755,15,0,243),
    (32756,15,0,244), (32757,15,0,245), (32758,15,0,246), (32759,15,0,247),
    (32760,15,0,248), (32761,15,0,249), (32762,15,0,250), (32763,15,0,251),
    (32764,15,0,252), (32765,15,0,253), (32766,15,0,254), (32767,15,0,255),
    (6,4,127,0),
];

/// Longest VLC codeword, in bits (the table's longest raw code is 15 bits;
/// a nonzero-level entry gains a 16th sign bit).
const VLC_MAX_LEN: usize = 16;

#[derive(Clone, Copy)]
struct VlcSlot {
    /// 0 when this 15-bit window matches no valid codeword (shouldn't happen
    /// with well-formed input, but a corrupt/random stream can hit it).
    len: u8,
    run: u8,
    level: i16,
}

const INVALID_VLC_SLOT: VlcSlot = VlcSlot { len: 0, run: 0, level: 0 };

/// Direct-lookup VLC table: index by the next [`VLC_MAX_LEN`] bits, get the
/// codeword's length/run/level in O(1). Built once from [`DV_VLC_TABLE`],
/// widening each nonzero-level entry with its sign bit.
fn vlc_lookup() -> &'static [VlcSlot] {
    static TABLE: OnceLock<Vec<VlcSlot>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = vec![INVALID_VLC_SLOT; 1 << VLC_MAX_LEN];
        let mut insert = |bits: u16, len: u8, run: u8, level: i16| {
            let shift = VLC_MAX_LEN - len as usize;
            let base = (bits as usize) << shift;
            for suffix in 0..(1usize << shift) {
                table[base | suffix] = VlcSlot { len, run, level };
            }
        };
        for &(bits, len, run, level) in DV_VLC_TABLE.iter() {
            if level == 0 {
                insert(bits, len, run, 0);
            } else {
                insert(bits << 1, len + 1, run, level as i16);
                insert((bits << 1) | 1, len + 1, run, -(level as i16));
            }
        }
        table
    })
}

// ---------------------------------------------------------------------
// Bit reading.
// ---------------------------------------------------------------------

/// Unpacks bytes into individual bits, MSB first — the DV bitstream's own
/// bit order.
fn bits_from_bytes(bytes: &[u8]) -> Vec<bool> {
    let mut bits = Vec::with_capacity(bytes.len() * 8);
    for &byte in bytes {
        for i in (0..8).rev() {
            bits.push((byte >> i) & 1 == 1);
        }
    }
    bits
}

/// Reads a fixed bit sequence forward; reading past the end yields zero bits
/// (so a partial codeword just fails its length check rather than panicking
/// or wrapping).
struct BitReader<'a> {
    bits: &'a [bool],
    pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(bits: &'a [bool]) -> Self {
        BitReader { bits, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bits.len().saturating_sub(self.pos)
    }

    /// Unread bits, for handing off to the next decode pass's pool.
    fn tail(&self) -> &'a [bool] {
        if self.pos >= self.bits.len() {
            &[]
        } else {
            &self.bits[self.pos..]
        }
    }

    fn peek_bits(&self, n: usize) -> u32 {
        let mut value = 0u32;
        for i in 0..n {
            value <<= 1;
            if self.bits.get(self.pos + i).copied().unwrap_or(false) {
                value |= 1;
            }
        }
        value
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
    }

    fn read_bits(&mut self, n: usize) -> u32 {
        let value = self.peek_bits(n);
        self.skip(n);
        value
    }

    fn read_signed(&mut self, n: usize) -> i32 {
        let value = self.read_bits(n) as i32;
        let sign_bit = 1 << (n - 1);
        if value & sign_bit != 0 {
            value - (1 << n)
        } else {
            value
        }
    }
}

// ---------------------------------------------------------------------
// One DCT block's decode state, threaded across the 3 spill passes.
// ---------------------------------------------------------------------

#[derive(Clone)]
struct BlockState {
    /// Coefficients in natural (row-major) 8×8 order, ready for the IDCT.
    coeffs: [i32; 64],
    /// Zigzag-scan cursor: `64` (or beyond) once the block is complete.
    pos: usize,
    dct_mode: u8,
    class1: u8,
    /// Bits peeked but not consumed because they weren't enough to complete
    /// the next VLC codeword — the DV bitstream requires these to prefix
    /// whatever new bits this specific (not-yet-complete) block reads next,
    /// rather than being discarded. Empty once the block is `done()`.
    pending: Vec<bool>,
}

impl BlockState {
    fn done(&self) -> bool {
        self.pos >= 64
    }

    fn scan_table(&self) -> &'static [u8; 64] {
        if self.dct_mode == 0 {
            &ZIGZAG_8X8
        } else {
            &ZIGZAG_248
        }
    }
}

/// Decodes AC run/level pairs into `block`, stopping cleanly when the block
/// completes (a run pushes `pos` to 64 or beyond — including the deliberate
/// `(run 127, level 0)` end-of-block code), when not enough bits remain
/// anywhere for a full codeword, or when the next codeword doesn't match any
/// valid entry (a corrupt bitstream: stop rather than trust garbage).
///
/// `block.pending` — bits an earlier call peeked but couldn't use because
/// they weren't enough to complete a codeword — must prefix whatever new
/// bits `reader` supplies: the DV bitstream is a per-block bit *stream*
/// spanning its own budget, its macroblock's spillover, and its video
/// segment's spillover, not three independent buffers, so a VLC codeword can
/// straddle a pass boundary. Getting this wrong (discarding those bits
/// instead of prefixing them next time) desyncs every codeword after the
/// first dropped one, decoding plausible-looking but wrong coefficients —
/// exactly the class of bug this function exists to avoid.
///
/// `reader` may be shared across several blocks in the same pass (pass 2's
/// macroblock-level pool, pass 3's video-segment-level pool): when this call
/// finishes `block` cleanly, `reader` only advances by the bits this block
/// actually consumed, leaving the rest for the next block. Only when there
/// aren't enough bits anywhere for one more codeword does `reader` become
/// fully spent — which is correct, since at that point there's nothing left
/// for another block sharing it either.
fn decode_ac(reader: &mut BitReader, block: &mut BlockState, qno: u8) {
    let pending_len = block.pending.len();
    let mut combined = std::mem::take(&mut block.pending);
    combined.extend_from_slice(reader.tail());

    let scan_table = *block.scan_table();
    let mut r = BitReader::new(&combined);
    loop {
        if block.done() {
            break;
        }
        let remaining = r.remaining();
        if remaining == 0 {
            break;
        }
        let peek_len = remaining.min(VLC_MAX_LEN);
        let window = r.peek_bits(VLC_MAX_LEN);
        let slot = vlc_lookup()[window as usize];
        if slot.len == 0 || slot.len as usize > peek_len {
            break; // not enough bits anywhere for a full codeword, or no match
        }
        r.skip(slot.len as usize);
        let new_pos = block.pos + slot.run as usize + 1;
        if new_pos >= 64 {
            block.pos = new_pos;
            break;
        }
        let coeff = dequantize(slot.level as i32, block.dct_mode, block.class1, qno, new_pos);
        block.coeffs[scan_table[new_pos] as usize] = coeff;
        block.pos = new_pos;
    }

    if block.done() {
        // Only the bits this block actually used came from `reader`; the
        // rest stays available to whatever block reads from it next.
        let consumed_from_reader = r.pos.saturating_sub(pending_len);
        reader.skip(consumed_from_reader.min(reader.remaining()));
        block.pending.clear();
    } else {
        // Nothing anywhere completes the next codeword: the whole (short,
        // under 16-bit) remainder is claimed as this block's carry, and
        // `reader` — which contributed all of it — has nothing left for
        // any other block either.
        block.pending = r.tail().to_vec();
        reader.pos = reader.bits.len();
    }
}

/// Decodes one macroblock's 6 DCT blocks (pass 1: each block's own budget;
/// pass 2: this macroblock's leftover pool), returning the finished blocks
/// and this macroblock's contribution to the video-segment-level pool (only
/// non-empty when every block finished with room to spare).
fn decode_macroblock(payload: &[u8], qno: u8) -> ([BlockState; 6], Vec<bool>) {
    let mut blocks: Vec<BlockState> = Vec::with_capacity(6);
    let mut mb_pool: Vec<bool> = Vec::new();

    // Pass 1.
    for j in 0..6 {
        let offset = BLOCK_BYTE_OFFSETS[j];
        let len = BLOCK_BYTE_LENS[j];
        let block_bytes = payload.get(offset..offset + len).unwrap_or(&[]);
        let bits = bits_from_bytes(block_bytes);
        let mut reader = BitReader::new(&bits);

        let (dc, dct_mode, class1) = if bits.len() >= BLOCK_HEADER_BITS {
            (reader.read_signed(9), reader.read_bits(1) as u8, reader.read_bits(2) as u8)
        } else {
            (0, 0, 0) // torn input: falls back to a neutral, silent block
        };

        let mut block = BlockState { coeffs: [0; 64], pos: 0, dct_mode, class1, pending: Vec::new() };
        block.coeffs[0] = dc * 4 + 1024;
        decode_ac(&mut reader, &mut block, qno);
        if block.done() {
            mb_pool.extend_from_slice(reader.tail());
        }
        blocks.push(block);
    }

    // Pass 2.
    let mut reader = BitReader::new(&mb_pool);
    let mut all_finished = true;
    for block in blocks.iter_mut() {
        if !block.done() {
            if reader.remaining() == 0 {
                all_finished = false;
                break;
            }
            decode_ac(&mut reader, block, qno);
            if !block.done() {
                all_finished = false;
                break;
            }
        }
    }
    let vs_contribution = if all_finished { reader.tail().to_vec() } else { Vec::new() };

    (blocks.try_into().unwrap_or_else(|_| unreachable!("exactly 6 DCT blocks per macroblock")), vs_contribution)
}

// ---------------------------------------------------------------------
// IDCT — a plain, from-scratch separable inverse DCT (correctness over
// speed). Reproduces ffmpeg's normalization exactly: an all-DC 8×8 block's
// spatial output is `dc / 8`, matching this module's `dc_9bit*4 + 1024` DC
// formula with no separate output level shift.
// ---------------------------------------------------------------------

fn cosine_table(n: usize) -> &'static [Vec<f64>] {
    static TABLE_8: OnceLock<Vec<Vec<f64>>> = OnceLock::new();
    static TABLE_4: OnceLock<Vec<Vec<f64>>> = OnceLock::new();
    fn build(n: usize) -> Vec<Vec<f64>> {
        (0..n)
            .map(|x| {
                (0..n)
                    .map(|u| {
                        ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / (2 * n) as f64).cos()
                    })
                    .collect()
            })
            .collect()
    }
    match n {
        8 => TABLE_8.get_or_init(|| build(8)),
        4 => TABLE_4.get_or_init(|| build(4)),
        _ => unreachable!("only 8- and 4-point IDCTs are used"),
    }
}

fn coefficient_norm(_n: usize, i: usize) -> f64 {
    if i == 0 {
        std::f64::consts::FRAC_1_SQRT_2
    } else {
        1.0
    }
}

/// Separable 2D inverse DCT-III of a `w`(horizontal)×`h`(vertical) block of
/// natural-order (row-major) coefficients, scaled by `output_scale` (1.0 for
/// a standalone orthonormal transform; [`idct_248`] needs an extra
/// `1/sqrt(2)` — see its doc comment), rounded and clamped to `u8`.
fn idct2d(coeffs: &[i32], w: usize, h: usize, output_scale: f64) -> Vec<u8> {
    let cos_w = cosine_table(w);
    let cos_h = cosine_table(h);
    let scale_h = (2.0 / h as f64).sqrt();
    let scale_w = (2.0 / w as f64).sqrt() * output_scale;

    let mut interm = vec![0f64; w * h]; // [y*w + u]: inverse over v only.
    for u in 0..w {
        for y in 0..h {
            let mut sum = 0.0;
            for v in 0..h {
                let f = coeffs[v * w + u];
                if f != 0 {
                    sum += coefficient_norm(h, v) * f as f64 * cos_h[y][v];
                }
            }
            interm[y * w + u] = sum * scale_h;
        }
    }

    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0.0;
            for u in 0..w {
                let g = interm[y * w + u];
                if g != 0.0 {
                    sum += coefficient_norm(w, u) * g * cos_w[x][u];
                }
            }
            out[y * w + x] = (sum * scale_w).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn idct_8x8(coeffs: &[i32; 64]) -> [u8; 64] {
    idct2d(coeffs, 8, 8, 1.0).try_into().unwrap_or_else(|_| unreachable!("8x8 IDCT always returns 64 samples"))
}

/// The field-interleaved "248" IDCT. `coeffs` is *not* two independently-
/// transformable 4×8 field blocks sitting at natural rows 0/2/4/6 and
/// 1/3/5/7 — that would skip the row-pair butterfly ffmpeg's own
/// `ff_simple_idct248_put` (`libavcodec/simple_idct.c`) performs first: for
/// each of the 4 natural row pairs `(2k, 2k+1)`, it takes their elementwise
/// *sum* and *difference* (not the raw rows) as the two 4×8 coefficient sets
/// to inverse-transform, then writes the sum-transform's output to the even
/// spatial rows and the difference-transform's to the odd ones. Reading the
/// natural rows directly (this function's previous, buggy form) silently
/// drops all the cross-field information the sum/difference carries;
/// wherever the two fields actually agree that information is ~0 and the bug
/// is invisible, which is exactly why progressive/no-motion content decoded
/// fine while real interlaced motion — where the fields differ — produced
/// this module's characteristic localized block garble (issue #29).
///
/// The raw elementwise sum/difference is *not* an orthonormal basis change
/// (unlike a properly normalized `(a+b)/sqrt(2)`, `(a-b)/sqrt(2)` Hadamard
/// pair) — ffmpeg's own `ff_simple_idct248_put` comment flags this
/// ("the butterfly must be multiplied by 0.5 * sqrt(2.0)"), and it fixes it
/// up inside its fixed-point scaling constants (`C_SHIFT`). This function
/// applies that same `1/sqrt(2)` correction explicitly via `idct2d`'s
/// `output_scale`, confirmed empirically against ffmpeg's own decode: without
/// it, every 248 block comes out a factor of `sqrt(2)` too bright.
fn idct_248(coeffs: &[i32; 64]) -> [u8; 64] {
    let mut sum_rows = [0i32; 32];
    let mut diff_rows = [0i32; 32];
    for k in 0..4 {
        for c in 0..8 {
            let a = coeffs[(2 * k) * 8 + c];
            let b = coeffs[(2 * k + 1) * 8 + c];
            sum_rows[k * 8 + c] = a + b;
            diff_rows[k * 8 + c] = a - b;
        }
    }
    let out_sum = idct2d(&sum_rows, 8, 4, std::f64::consts::FRAC_1_SQRT_2);
    let out_diff = idct2d(&diff_rows, 8, 4, std::f64::consts::FRAC_1_SQRT_2);
    let mut out = [0u8; 64];
    for k in 0..4 {
        for c in 0..8 {
            out[(2 * k) * 8 + c] = out_sum[k * 8 + c];
            out[(2 * k + 1) * 8 + c] = out_diff[k * 8 + c];
        }
    }
    out
}

fn idct(block: &BlockState) -> [u8; 64] {
    if block.dct_mode == 0 {
        idct_8x8(&block.coeffs)
    } else {
        idct_248(&block.coeffs)
    }
}

// ---------------------------------------------------------------------
// Macroblock/superblock placement (ffmpeg `dv.c`'s `dv_calc_mb_coordinates`,
// `case 720` branches).
// ---------------------------------------------------------------------

/// Per-macroblock-index (0..5) DIF-sequence cyclic offset, shared by both
/// standards' placement formulas.
const PLACEMENT_SEQ_OFFSET: [usize; 5] = [2, 6, 8, 0, 4];

/// PAL 4:2:0's per-macroblock-index horizontal shuffle base.
const PAL_X_SHUFFLE: [usize; 5] = [18, 9, 27, 0, 36];
/// PAL 4:2:0's per-video-segment-slot (0..27) vertical shuffle.
#[rustfmt::skip]
const PAL_Y_SHUFFLE: [usize; 27] = [
    0, 1, 2, 2, 1, 0,
    0, 1, 2, 2, 1, 0,
    0, 1, 2, 2, 1, 0,
    0, 1, 2, 2, 1, 0,
    0, 1, 2,
];

/// Returns a macroblock's top-left corner, in 8-pixel units, for PAL 4:2:0.
fn pal_macroblock_xy(seq: usize, slot: usize, m: usize) -> (usize, usize) {
    let x = PAL_X_SHUFFLE[m] + slot / 3;
    let y = PAL_Y_SHUFFLE[slot] + ((seq + PLACEMENT_SEQ_OFFSET[m]) % 12) * 3;
    (2 * x, 2 * y)
}

/// NTSC 4:1:1's per-macroblock-index horizontal shuffle base.
const NTSC_X_SHUFFLE: [usize; 5] = [9, 4, 13, 0, 18];
/// NTSC 4:1:1's per-video-segment-slot-plus-offset (0..30) vertical shuffle.
#[rustfmt::skip]
const NTSC_Y_SHUFFLE: [usize; 30] = [
    0, 1, 2, 3, 4, 5, 5, 4, 3, 2, 1, 0,
    0, 1, 2, 3, 4, 5, 5, 4, 3, 2, 1, 0,
    0, 1, 2, 3, 4, 5,
];

/// Column (in 8-pixel units) at/after which a macroblock is in NTSC's
/// narrower rightmost superblock column (720 / 32 = 22.5 macroblocks wide,
/// so the last column is a half-width 16px band handled specially).
const NTSC_LAST_COLUMN_MB_X: usize = 88;

/// Returns a macroblock's top-left corner, in 8-pixel units, for NTSC 4:1:1.
fn ntsc_macroblock_xy(seq: usize, slot: usize, m: usize) -> (usize, usize) {
    let i = (seq + PLACEMENT_SEQ_OFFSET[m]) % 10;
    let k = slot + if m == 1 || m == 2 { 3 } else { 0 };
    let x = NTSC_X_SHUFFLE[m] + k / 6;
    let mb_x = 4 * x;
    let y = if mb_x >= NTSC_LAST_COLUMN_MB_X {
        2 * NTSC_Y_SHUFFLE[k] + i * 6
    } else {
        NTSC_Y_SHUFFLE[k] + i * 6
    };
    (mb_x, y)
}

// ---------------------------------------------------------------------
// Plane storage and pixel placement.
// ---------------------------------------------------------------------

struct Planes {
    y: Vec<u8>,
    cb: Vec<u8>,
    cr: Vec<u8>,
    width: usize,
    height: usize,
    chroma_width: usize,
    chroma_height: usize,
}

impl Planes {
    fn new(standard: VideoStandard) -> Self {
        let width = standard.width();
        let height = standard.height();
        let (chroma_width, chroma_height) = match standard {
            VideoStandard::Pal => (width / 2, height / 2),
            VideoStandard::Ntsc => (width / 4, height),
        };
        Planes {
            y: vec![0u8; width * height],
            cb: vec![128u8; chroma_width * chroma_height],
            cr: vec![128u8; chroma_width * chroma_height],
            width,
            height,
            chroma_width,
            chroma_height,
        }
    }

    fn write_luma_block(&mut self, px: usize, py: usize, tile: &[u8; 64]) {
        write_tile(&mut self.y, self.width, self.height, px, py, tile);
    }

    fn write_chroma_block(&mut self, chroma: bool, cx: usize, cy: usize, tile: &[u8; 64]) {
        let plane = if chroma { &mut self.cb } else { &mut self.cr };
        write_tile(plane, self.chroma_width, self.chroma_height, cx, cy, tile);
    }

    /// NTSC's narrow last superblock column: an 8×8 chroma block's left 4
    /// columns land at the normal position, its right 4 columns 8 rows
    /// below (same column window) — ffmpeg's special-cased handling for a
    /// column too narrow to hold a full 32px-wide chroma block's usual span.
    fn write_split_chroma_block(&mut self, chroma: bool, cx: usize, cy: usize, tile: &[u8; 64]) {
        let plane = if chroma { &mut self.cb } else { &mut self.cr };
        for r in 0..8 {
            for c in 0..4 {
                set(plane, self.chroma_width, self.chroma_height, cx + c, cy + r, tile[r * 8 + c]);
                set(plane, self.chroma_width, self.chroma_height, cx + c, cy + 8 + r, tile[r * 8 + 4 + c]);
            }
        }
    }
}

fn set(plane: &mut [u8], width: usize, height: usize, x: usize, y: usize, value: u8) {
    if x < width && y < height {
        plane[y * width + x] = value;
    }
}

/// Writes one already-IDCT'd 8×8 tile into `plane` at `(px, py)`.
fn write_tile(plane: &mut [u8], width: usize, height: usize, px: usize, py: usize, tile: &[u8; 64]) {
    for r in 0..8 {
        for c in 0..8 {
            set(plane, width, height, px + c, py + r, tile[r * 8 + c]);
        }
    }
}

/// Renders one macroblock's 6 already-IDCT'd tiles into the planes at
/// `(mb_x, mb_y)` (8-pixel units), per the standard's macroblock shape.
fn place_macroblock(planes: &mut Planes, standard: VideoStandard, mb_x: usize, mb_y: usize, tiles: &[[u8; 64]; 6]) {
    let px = mb_x * 8;
    let py = mb_y * 8;
    match standard {
        VideoStandard::Pal => {
            planes.write_luma_block(px, py, &tiles[0]);
            planes.write_luma_block(px + 8, py, &tiles[1]);
            planes.write_luma_block(px, py + 8, &tiles[2]);
            planes.write_luma_block(px + 8, py + 8, &tiles[3]);
            planes.write_chroma_block(false, mb_x / 2 * 8, mb_y / 2 * 8, &tiles[4]); // Cr
            planes.write_chroma_block(true, mb_x / 2 * 8, mb_y / 2 * 8, &tiles[5]); // Cb
        }
        VideoStandard::Ntsc => {
            let last_column = mb_x >= NTSC_LAST_COLUMN_MB_X;
            if last_column {
                // Reverts to a plain 16x16 2x2 tile, like PAL.
                planes.write_luma_block(px, py, &tiles[0]);
                planes.write_luma_block(px + 8, py, &tiles[1]);
                planes.write_luma_block(px, py + 8, &tiles[2]);
                planes.write_luma_block(px + 8, py + 8, &tiles[3]);
            } else {
                // The real 32x8 macroblock: 4 Y blocks side by side in one row.
                planes.write_luma_block(px, py, &tiles[0]);
                planes.write_luma_block(px + 8, py, &tiles[1]);
                planes.write_luma_block(px + 16, py, &tiles[2]);
                planes.write_luma_block(px + 24, py, &tiles[3]);
            }
            let cx = mb_x / 4 * 8;
            let cy = py;
            if last_column {
                planes.write_split_chroma_block(false, cx, cy, &tiles[4]);
                planes.write_split_chroma_block(true, cx, cy, &tiles[5]);
            } else {
                planes.write_chroma_block(false, cx, cy, &tiles[4]);
                planes.write_chroma_block(true, cx, cy, &tiles[5]);
            }
        }
    }
}

// ---------------------------------------------------------------------
// Video segment / frame decode.
// ---------------------------------------------------------------------

/// Decodes one video segment (5 macroblocks' worth of bytes, 400 total) and
/// paints its macroblocks into `planes`.
fn decode_video_segment(segment_bytes: &[u8], seq: usize, slot: usize, standard: VideoStandard, planes: &mut Planes) {
    let mut mb_blocks: Vec<[BlockState; 6]> = Vec::with_capacity(MACROBLOCKS_PER_SEGMENT);
    let mut mb_qnos: Vec<u8> = Vec::with_capacity(MACROBLOCKS_PER_SEGMENT);
    let mut vs_pool: Vec<bool> = Vec::new();

    for m in 0..MACROBLOCKS_PER_SEGMENT {
        let start = m * MACROBLOCK_BYTES;
        let mb_bytes = segment_bytes.get(start..start + MACROBLOCK_BYTES).unwrap_or(&[]);
        let qno = mb_bytes.get(3).copied().unwrap_or(0) & 0x0f;
        let payload = mb_bytes.get(MACROBLOCK_HEADER_BYTES..MACROBLOCK_BYTES).unwrap_or(&[]);
        let (blocks, contribution) = decode_macroblock(payload, qno);
        vs_pool.extend(contribution);
        mb_blocks.push(blocks);
        mb_qnos.push(qno);
    }

    // Pass 3: the whole video segment's leftover bits, in macroblock-major,
    // block-minor order.
    let mut reader = BitReader::new(&vs_pool);
    'segment: for (m, blocks) in mb_blocks.iter_mut().enumerate() {
        for block in blocks.iter_mut() {
            if !block.done() {
                if reader.remaining() == 0 {
                    break 'segment;
                }
                decode_ac(&mut reader, block, mb_qnos[m]);
            }
        }
    }

    for (m, blocks) in mb_blocks.iter().enumerate() {
        let (mb_x, mb_y) = match standard {
            VideoStandard::Pal => pal_macroblock_xy(seq, slot, m),
            VideoStandard::Ntsc => ntsc_macroblock_xy(seq, slot, m),
        };
        let tiles: [[u8; 64]; 6] = std::array::from_fn(|j| idct(&blocks[j]));
        place_macroblock(planes, standard, mb_x, mb_y, &tiles);
    }
}

/// Concatenates a DIF sequence's 135 video DIF blocks, in order, into one
/// flat buffer — 27 video segments of 5 macroblocks (400 bytes) each.
fn collect_video_bytes(sequence_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(VIDEO_SEGMENTS_PER_SEQUENCE * MACROBLOCKS_PER_SEGMENT * DIF_BLOCK_BYTES);
    for pos in 0..DIF_BLOCKS_PER_SEQUENCE {
        if is_video_block_position(pos) {
            let start = pos * DIF_BLOCK_BYTES;
            if let Some(block) = sequence_bytes.get(start..start + DIF_BLOCK_BYTES) {
                out.extend_from_slice(block);
            }
        }
    }
    out
}

/// Clamps a BT.601 studio-range (16-235/16-240) Y'CbCr triple to full-range
/// 8-bit RGB.
fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let yf = y as f64 - 16.0;
    let cbf = cb as f64 - 128.0;
    let crf = cr as f64 - 128.0;
    let clamp = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    [
        clamp(1.164 * yf + 1.596 * crf),
        clamp(1.164 * yf - 0.392 * cbf - 0.813 * crf),
        clamp(1.164 * yf + 2.017 * cbf),
    ]
}

fn chroma_index(standard: VideoStandard, x: usize, y: usize) -> (usize, usize) {
    match standard {
        VideoStandard::Pal => (x / 2, y / 2),
        VideoStandard::Ntsc => (x / 4, y),
    }
}

fn render(planes: &Planes, standard: VideoStandard) -> RgbImage {
    let width = planes.width;
    let height = planes.height;
    let mut pixels = vec![0u8; width * height * 3];
    for row in 0..height {
        for col in 0..width {
            let (cx, cy) = chroma_index(standard, col, row);
            let cx = cx.min(planes.chroma_width.saturating_sub(1));
            let cy = cy.min(planes.chroma_height.saturating_sub(1));
            let y = planes.y[row * width + col];
            let cb = planes.cb[cy * planes.chroma_width + cx];
            let cr = planes.cr[cy * planes.chroma_width + cx];
            let rgb = ycbcr_to_rgb(y, cb, cr);
            let idx = (row * width + col) * 3;
            pixels[idx..idx + 3].copy_from_slice(&rgb);
        }
    }
    RgbImage { width, height, pixels }
}

/// Whether `bytes` carries [`crate::dv::synth`]'s synthetic fixture payload
/// (a solid color descriptor, not real DV video) — same check as
/// [`crate::dv::decoder::MinimalDvDecoder`]'s, so synthetic fixtures used
/// elsewhere in the test suite still decode to a flat frame here rather than
/// as garbage "real" DV.
fn is_synthetic(bytes: &[u8]) -> bool {
    bytes.len() >= PAYLOAD_MAGIC_RANGE.end
        && bytes[0] == HEADER_SECTION_ID
        && bytes[PAYLOAD_MAGIC_RANGE] == SYNTH_MAGIC
}

fn decode_real_frame(bytes: &[u8], standard: VideoStandard) -> RgbImage {
    let mut planes = Planes::new(standard);
    for seq in 0..standard.dif_sequences() {
        let start = seq * SEQUENCE_BYTES;
        let Some(sequence_bytes) = bytes.get(start..start + SEQUENCE_BYTES) else {
            continue; // torn frame: this sequence stays at the planes' black default
        };
        let video_bytes = collect_video_bytes(sequence_bytes);
        for slot in 0..VIDEO_SEGMENTS_PER_SEQUENCE {
            let seg_start = slot * MACROBLOCKS_PER_SEGMENT * MACROBLOCK_BYTES;
            let Some(segment_bytes) =
                video_bytes.get(seg_start..seg_start + MACROBLOCKS_PER_SEGMENT * MACROBLOCK_BYTES)
            else {
                continue;
            };
            decode_video_segment(segment_bytes, seq, slot, standard, &mut planes);
        }
    }
    render(&planes, standard)
}

/// Decodes a raw DV frame's video DIF blocks into an [`RgbImage`] — the
/// full-fidelity [`DvDecoder`]. See the module doc for the decode pipeline
/// and this decoder's fallback behavior on undecodable input.
pub struct DifDvVideoDecoder;

impl DvDecoder for DifDvVideoDecoder {
    fn decode(&self, frame: &DvFrame) -> RgbImage {
        let bytes = frame.as_bytes();
        let Some(standard) = VideoStandard::of_frame(frame) else {
            // Too short/long to be a real standard's frame at all: same
            // PAL-black fallback MinimalDvDecoder and DifDvAudioDecoder use.
            return RgbImage::solid(VideoStandard::Pal.width(), VideoStandard::Pal.height(), [0, 0, 0]);
        };
        if is_synthetic(bytes) {
            return RgbImage::solid(standard.width(), standard.height(), [0, 0, 0]);
        }
        decode_real_frame(bytes, standard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::{synth, NTSC_FRAME_BYTES, PAL_FRAME_BYTES};

    fn mean_channel(image: &RgbImage, channel: usize) -> f64 {
        let sum: u64 = image.pixels.iter().skip(channel).step_by(3).map(|&b| b as u64).sum();
        sum as f64 / (image.pixels.len() / 3) as f64
    }

    fn assert_every_pixel_near(image: &RgbImage, expected: [u8; 3], tolerance: u8) {
        for (i, chunk) in image.pixels.chunks(3).enumerate() {
            for c in 0..3 {
                assert!(
                    chunk[c].abs_diff(expected[c]) <= tolerance,
                    "pixel {i} channel {c} = {} too far from expected {}",
                    chunk[c],
                    expected[c],
                );
            }
        }
        for c in 0..3 {
            let mean = mean_channel(image, c);
            assert!(
                (mean - expected[c] as f64).abs() <= 6.0,
                "channel {c} mean {mean} too far from expected {}",
                expected[c],
            );
        }
    }

    mod solid_color_fixtures {
        use super::*;

        const PAL_RED: &[u8] = include_bytes!("../../fixtures/reference-pal-red.dv");
        const PAL_GREEN: &[u8] = include_bytes!("../../fixtures/reference-pal-green.dv");
        const PAL_BLUE: &[u8] = include_bytes!("../../fixtures/reference-pal-blue.dv");
        const PAL_WHITE: &[u8] = include_bytes!("../../fixtures/reference-pal-white.dv");
        const NTSC_BLUE: &[u8] = include_bytes!("../../fixtures/reference-ntsc-blue.dv");
        const NTSC_WHITE: &[u8] = include_bytes!("../../fixtures/reference-ntsc-white.dv");

        fn first_frame(clip: &[u8], frame_bytes: usize) -> DvFrame {
            DvFrame::new(clip[..frame_bytes].to_vec())
        }

        #[test]
        fn pal_red_decodes_to_solid_red() {
            let image = DifDvVideoDecoder.decode(&first_frame(PAL_RED, PAL_FRAME_BYTES));
            assert_eq!((image.width, image.height), (720, 576));
            assert_every_pixel_near(&image, [255, 0, 0], 14);
        }

        #[test]
        fn pal_green_decodes_to_solid_green() {
            // ffmpeg's `color=green` is the CSS/X11 half-intensity green.
            let image = DifDvVideoDecoder.decode(&first_frame(PAL_GREEN, PAL_FRAME_BYTES));
            assert_every_pixel_near(&image, [0, 128, 0], 14);
        }

        #[test]
        fn pal_blue_decodes_to_solid_blue() {
            let image = DifDvVideoDecoder.decode(&first_frame(PAL_BLUE, PAL_FRAME_BYTES));
            assert_every_pixel_near(&image, [0, 0, 255], 14);
        }

        #[test]
        fn pal_white_decodes_to_solid_white() {
            let image = DifDvVideoDecoder.decode(&first_frame(PAL_WHITE, PAL_FRAME_BYTES));
            assert_every_pixel_near(&image, [255, 255, 255], 14);
        }

        #[test]
        fn ntsc_blue_decodes_to_solid_blue() {
            let image = DifDvVideoDecoder.decode(&first_frame(NTSC_BLUE, NTSC_FRAME_BYTES));
            assert_eq!((image.width, image.height), (720, 480));
            assert_every_pixel_near(&image, [0, 0, 255], 14);
        }

        #[test]
        fn ntsc_white_decodes_to_solid_white() {
            let image = DifDvVideoDecoder.decode(&first_frame(NTSC_WHITE, NTSC_FRAME_BYTES));
            assert_every_pixel_near(&image, [255, 255, 255], 14);
        }
    }

    mod testsrc_oracle {
        use super::*;

        const PAL_TESTSRC_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-testsrc.dv");
        const PAL_TESTSRC_JPG: &[u8] = include_bytes!("../../fixtures/reference-pal-testsrc.jpg");
        const NTSC_TESTSRC_DV: &[u8] = include_bytes!("../../fixtures/reference-ntsc-testsrc.dv");
        const NTSC_TESTSRC_JPG: &[u8] = include_bytes!("../../fixtures/reference-ntsc-testsrc.jpg");

        const CELL: usize = 16;

        /// Per-16x16-cell mean-RGB comparison against ffmpeg's own decode
        /// (the JPEG oracle): catches a half-garbled image a global mean
        /// would hide.
        fn assert_matches_oracle(decoded: &RgbImage, oracle_jpg: &[u8]) {
            let oracle = image::load_from_memory(oracle_jpg).expect("valid JPEG oracle").to_rgb8();
            assert_eq!(decoded.width as u32, oracle.width());
            assert_eq!(decoded.height as u32, oracle.height());

            let mut global_diff = [0f64; 3];
            let mut cells = 0u32;
            let mut failures: Vec<String> = Vec::new();

            let mut cy = 0;
            while cy < decoded.height {
                let mut cx = 0;
                while cx < decoded.width {
                    let (mut d_sum, mut o_sum) = ([0u64; 3], [0u64; 3]);
                    let mut n = 0u64;
                    for y in cy..(cy + CELL).min(decoded.height) {
                        for x in cx..(cx + CELL).min(decoded.width) {
                            let idx = (y * decoded.width + x) * 3;
                            for c in 0..3 {
                                d_sum[c] += decoded.pixels[idx + c] as u64;
                            }
                            let op = oracle.get_pixel(x as u32, y as u32);
                            for c in 0..3 {
                                o_sum[c] += op[c] as u64;
                            }
                            n += 1;
                        }
                    }
                    cells += 1;
                    for c in 0..3 {
                        let d_mean = d_sum[c] as f64 / n as f64;
                        let o_mean = o_sum[c] as f64 / n as f64;
                        let diff = (d_mean - o_mean).abs();
                        global_diff[c] += diff;
                        if diff > 14.0 {
                            failures.push(format!(
                                "cell ({cx},{cy}) channel {c}: decoded {d_mean:.1} vs oracle {o_mean:.1} (diff {diff:.1})"
                            ));
                        }
                    }
                    cx += CELL;
                }
                cy += CELL;
            }

            assert!(
                failures.is_empty(),
                "{} of {} cells exceeded +/-14 tolerance:\n{}",
                failures.len(),
                cells,
                failures.join("\n"),
            );
            for c in 0..3 {
                let mean = global_diff[c] / cells as f64;
                assert!(mean < 6.0, "channel {c} global mean abs diff {mean} >= 6");
            }
        }


        #[test]
        fn pal_testsrc_matches_ffmpegs_decode_per_cell() {
            let frame = DvFrame::new(PAL_TESTSRC_DV[..PAL_FRAME_BYTES].to_vec());
            let image = DifDvVideoDecoder.decode(&frame);
            assert_matches_oracle(&image, PAL_TESTSRC_JPG);
        }

        #[test]
        fn ntsc_testsrc_matches_ffmpegs_decode_per_cell() {
            let frame = DvFrame::new(NTSC_TESTSRC_DV[..NTSC_FRAME_BYTES].to_vec());
            let image = DifDvVideoDecoder.decode(&frame);
            assert_matches_oracle(&image, NTSC_TESTSRC_JPG);
        }

        // Issue #29: interlaced (dct_mode=1, "248" 2x4x8 IDCT) fixtures, plus
        // progressive-motion and heavy-noise fixtures kept as regression pins
        // for the (already correct) 88 path.

        const PAL_INTERLACED_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-interlaced.dv");
        const PAL_INTERLACED_JPG: &[u8] = include_bytes!("../../fixtures/reference-pal-interlaced.jpg");
        const NTSC_INTERLACED_DV: &[u8] = include_bytes!("../../fixtures/reference-ntsc-interlaced.dv");
        const NTSC_INTERLACED_JPG: &[u8] = include_bytes!("../../fixtures/reference-ntsc-interlaced.jpg");
        const PAL_MOTION_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-motion.dv");
        const PAL_MOTION_JPG: &[u8] = include_bytes!("../../fixtures/reference-pal-motion.jpg");
        const PAL_HEAVYNOISE_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-heavynoise.dv");
        const PAL_HEAVYNOISE_JPG: &[u8] = include_bytes!("../../fixtures/reference-pal-heavynoise.jpg");

        #[test]
        fn pal_interlaced_matches_ffmpegs_decode_per_cell() {
            // The failing case: real interlaced content with inter-field
            // motion exercises dct_mode=1 "248" blocks throughout the frame.
            let frame = DvFrame::new(PAL_INTERLACED_DV[..PAL_FRAME_BYTES].to_vec());
            let image = DifDvVideoDecoder.decode(&frame);
            assert_matches_oracle(&image, PAL_INTERLACED_JPG);
        }

        #[test]
        fn ntsc_interlaced_matches_ffmpegs_decode_per_cell() {
            // NTSC's 4:1:1 chroma shapes the 248 path differently than
            // PAL's 4:2:0, so it needs its own fixture, not just PAL's.
            let frame = DvFrame::new(NTSC_INTERLACED_DV[..NTSC_FRAME_BYTES].to_vec());
            let image = DifDvVideoDecoder.decode(&frame);
            assert_matches_oracle(&image, NTSC_INTERLACED_JPG);
        }

        #[test]
        fn pal_motion_matches_ffmpegs_decode_per_cell() {
            // Progressive motion + light noise: regression pin for the
            // non-interlaced 88 path, which already passes today.
            let frame = DvFrame::new(PAL_MOTION_DV[..PAL_FRAME_BYTES].to_vec());
            let image = DifDvVideoDecoder.decode(&frame);
            assert_matches_oracle(&image, PAL_MOTION_JPG);
        }

        #[test]
        fn pal_heavynoise_matches_ffmpegs_decode_per_cell() {
            // Heavy noise: full quant/VLC stress, another regression pin
            // that already passes today.
            let frame = DvFrame::new(PAL_HEAVYNOISE_DV[..PAL_FRAME_BYTES].to_vec());
            let image = DifDvVideoDecoder.decode(&frame);
            assert_matches_oracle(&image, PAL_HEAVYNOISE_JPG);
        }
    }

    mod robustness {
        use super::*;

        #[test]
        fn an_all_zero_pal_frame_decodes_without_panicking() {
            // All-zero bytes are not a "no video" marker to this decoder —
            // they're a legitimate (if degenerate) VLC codeword sequence
            // (DV's shortest code, repeated), so the decode legitimately
            // produces a repeating textured pattern rather than a flat
            // color. What matters here is that it decodes at all, safely.
            let frame = DvFrame::new(vec![0u8; PAL_FRAME_BYTES]);
            let image = DifDvVideoDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 576));
            assert_eq!(image.pixels.len(), 720 * 576 * 3);
        }

        #[test]
        fn an_all_zero_ntsc_frame_decodes_without_panicking() {
            let frame = DvFrame::new(vec![0u8; NTSC_FRAME_BYTES]);
            let image = DifDvVideoDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 480));
            assert_eq!(image.pixels.len(), 720 * 480 * 3);
        }

        #[test]
        fn a_torn_frame_decodes_to_black_at_the_pal_fallback_geometry() {
            let frame = DvFrame::new(vec![0xAAu8; 1000]);
            let image = DifDvVideoDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 576));
            assert!(image.pixels.iter().all(|&b| b == 0));
        }

        #[test]
        fn an_empty_frame_decodes_to_black_without_panicking() {
            let frame = DvFrame::new(vec![]);
            let image = DifDvVideoDecoder.decode(&frame);
            assert!(image.pixels.iter().all(|&b| b == 0));
        }

        #[test]
        fn a_synthetic_frame_decodes_to_black_not_the_garbage_it_would_be_as_real_dv() {
            let frame = synth::encode_frame(VideoStandard::Pal, [10, 20, 30]);
            let image = DifDvVideoDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 576));
            assert!(
                image.pixels.iter().all(|&b| b == 0),
                "synth::encode_frame carries no real DV video, so it must render black, not noise",
            );
        }

        /// A tiny deterministic linear congruential generator — no
        /// `rand`/`Math.random`, per the test plan.
        struct Lcg(u64);
        impl Lcg {
            fn next_u8(&mut self) -> u8 {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (self.0 >> 33) as u8
            }
        }

        #[test]
        fn a_random_noise_pal_frame_never_panics_and_stays_in_bounds() {
            let mut lcg = Lcg(0xD1_5EA5E5_F00D_u64);
            let bytes: Vec<u8> = (0..PAL_FRAME_BYTES).map(|_| lcg.next_u8()).collect();
            let frame = DvFrame::new(bytes);

            let image = DifDvVideoDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 576));
            assert_eq!(image.pixels.len(), 720 * 576 * 3);
        }

        #[test]
        fn a_random_noise_ntsc_frame_never_panics_and_stays_in_bounds() {
            let mut lcg = Lcg(0x0BAD_C0DE_u64);
            let bytes: Vec<u8> = (0..NTSC_FRAME_BYTES).map(|_| lcg.next_u8()).collect();
            let frame = DvFrame::new(bytes);

            let image = DifDvVideoDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 480));
            assert_eq!(image.pixels.len(), 720 * 480 * 3);
        }

        #[test]
        fn a_bit_flipped_video_dif_block_degrades_locally_without_panicking() {
            // Corrupt only the video-block region of frame 0 of an otherwise
            // real, valid DV clip: the rest of the picture should be
            // unaffected, and the corrupted block must not panic or corrupt
            // neighboring blocks (checked indirectly: decode succeeds and
            // still has the right shape).
            const PAL_RED: &[u8] = include_bytes!("../../fixtures/reference-pal-red.dv");
            let mut bytes = PAL_RED[..PAL_FRAME_BYTES].to_vec();
            // First video DIF block of sequence 0 starts right after the
            // header/subcode/vaux (position 6 is audio, position 7 is the
            // first video block).
            let corrupt_start = 7 * DIF_BLOCK_BYTES;
            for b in bytes[corrupt_start..corrupt_start + DIF_BLOCK_BYTES].iter_mut() {
                *b ^= 0xFF;
            }
            let frame = DvFrame::new(bytes);

            let image = DifDvVideoDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 576));
            assert_eq!(image.pixels.len(), 720 * 576 * 3);
        }
    }
}
