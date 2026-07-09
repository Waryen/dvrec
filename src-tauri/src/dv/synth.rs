//! Generator for **synthetic** DV fixtures: valid PAL/NTSC geometry (correct
//! frame size and DIF-sequence count per standard) carrying a simplified,
//! self-describing payload. It lets the whole pipeline run in CI without a
//! real WinDV capture; a real `pal-sample.dv` is a separate follow-up
//! (ADR-0002, issue #3 brief).
//!
//! ## Layout (a documented synthetic subset of DV, not full DCT video)
//!
//! A frame is `standard.dif_sequences()` sequences of
//! `DIF_BLOCKS_PER_SEQUENCE` DIF blocks of `DIF_BLOCK_BYTES` bytes. Block 0 of
//! every sequence is a DIF header block whose first byte is
//! [`HEADER_SECTION_ID`] and whose byte 3 carries the DIF-sequence-flag
//! exactly where real DV puts it, so standard sniffing works on synthetic and
//! real streams alike. The synthetic payload sits after the flag byte, in
//! sequence 0's header block:
//!
//! ```text
//! byte 0     : HEADER_SECTION_ID (0x1F)
//! bytes 1..3 : reserved (0)
//! byte 3     : DSF flag byte — bit 7 set for 625/50 (PAL), clear for NTSC
//! bytes 4..7 : SYNTH_MAGIC ("SYN") or GAP_MAGIC ("GAP", a dropout frame)
//! bytes 7..10: R, G, B      (the frame's solid color; SYN frames only)
//! bytes 10..12: audio-tone frequency, u16-LE Hz (SYN frames; 0 = silence)
//! byte 12    : audio-tone amplitude, u8 linear (SYN frames; 0 = silence)
//! ```
//!
//! Real DV interleaves ~1/25 s (PAL) of PCM audio through a frame's DIF blocks;
//! the synthetic subset stands in for it with a compact per-frame tone
//! descriptor that [`crate::dv::audio`] renders to PCM, keeping fixtures tiny.
//!
//! [`crate::dv::decoder`] and `MockDvSource`'s gap detection are the matched
//! readers of this layout.

use std::ops::Range;

use super::metadata::{write_recorded_datetime, RecordedDatetime};
use super::{DvFrame, DSF_BYTE_OFFSET, DSF_PAL_BIT, VideoStandard};

pub const DIF_BLOCK_BYTES: usize = 80;
pub const DIF_BLOCKS_PER_SEQUENCE: usize = 150;
pub const DIF_SEQUENCES_PAL: usize = 12;

/// First byte of a DIF header block (block 0 of each sequence).
pub const HEADER_SECTION_ID: u8 = 0x1F;
/// Marks sequence 0's header block as a synthetic-fixture payload.
pub const SYNTH_MAGIC: [u8; 3] = *b"SYN";
/// Marks a synthetic frame as a dropout: the tape carried no usable signal
/// for this frame slot, so a source replaying it reports signal loss.
pub const GAP_MAGIC: [u8; 3] = *b"GAP";

/// Where the payload magic and color sit in sequence 0's header block.
pub const PAYLOAD_MAGIC_RANGE: Range<usize> = 4..7;
pub const PAYLOAD_COLOR_RANGE: Range<usize> = 7..10;
/// Where a SYN frame's audio-tone descriptor sits, after the color: a sine
/// frequency (u16-LE Hz) and a linear amplitude (u8). The matched reader is
/// [`read_tone`], rendered to PCM by [`crate::dv::audio`] — the audio-side
/// mirror of the color, whose reader is [`crate::dv::decoder`].
pub const PAYLOAD_TONE_FREQ_RANGE: Range<usize> = 10..12;
pub const PAYLOAD_TONE_AMP_OFFSET: usize = 12;

/// The audio a synthetic frame carries: a single sine tone. A zero frequency
/// or amplitude is silence — the tone a plain [`encode_frame`] carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SynthTone {
    pub freq_hz: u16,
    pub amplitude: u8,
}

impl SynthTone {
    /// Silence: what a frame with no audio carries.
    pub const SILENT: SynthTone = SynthTone {
        freq_hz: 0,
        amplitude: 0,
    };
}

pub(crate) const SEQUENCE_BYTES: usize = DIF_BLOCKS_PER_SEQUENCE * DIF_BLOCK_BYTES;

/// One all-zero frame of the standard's size with a DIF header block (ID +
/// DSF flag) opening every sequence, ready for a payload in sequence 0.
fn frame_skeleton(standard: VideoStandard) -> Vec<u8> {
    let mut bytes = vec![0u8; standard.frame_bytes()];
    let dsf = match standard {
        VideoStandard::Pal => DSF_PAL_BIT,
        VideoStandard::Ntsc => 0,
    };
    for seq in 0..standard.dif_sequences() {
        bytes[seq * SEQUENCE_BYTES] = HEADER_SECTION_ID;
        bytes[seq * SEQUENCE_BYTES + DSF_BYTE_OFFSET] = dsf;
    }
    bytes
}

/// Encodes one synthetic DV frame filled with a single solid color and no
/// audio (silence). See [`encode_frame_with_audio`] to give the frame a tone.
pub fn encode_frame(standard: VideoStandard, color: [u8; 3]) -> DvFrame {
    encode_frame_with_audio(standard, color, SynthTone::SILENT)
}

/// Encodes one synthetic DV frame with a solid color and a per-frame audio
/// tone, as the fixture carries so the preview has something to play.
pub fn encode_frame_with_audio(
    standard: VideoStandard,
    color: [u8; 3],
    tone: SynthTone,
) -> DvFrame {
    DvFrame::new(encode_frame_bytes(standard, color, tone))
}

/// Encodes one synthetic DV frame with a solid color, an audio tone, and the
/// tape's recorded date/time embedded as real REC DATE / REC TIME packs
/// (issue #11), the same packs
/// [`crate::dv::metadata::extract_recorded_datetime`] parses back out. This
/// is the writer half of that real parser's round-trip: the packs are
/// planted at genuine SUBCODE/VAUX offsets, not a synthetic stand-in. For a
/// frame with no recorded datetime at all — the SUBCODE/VAUX area left
/// zeroed, so extraction reports no datetime, as an untimestamped tape does
/// — call [`encode_frame_with_audio`] directly instead.
pub fn encode_frame_with_datetime(
    standard: VideoStandard,
    color: [u8; 3],
    tone: SynthTone,
    datetime: RecordedDatetime,
) -> DvFrame {
    let mut bytes = encode_frame_bytes(standard, color, tone);
    write_recorded_datetime(&mut bytes, datetime);
    DvFrame::new(bytes)
}

/// Shared byte-builder behind [`encode_frame_with_audio`] and
/// [`encode_frame_with_datetime`]: the skeleton plus color/tone payload.
fn encode_frame_bytes(standard: VideoStandard, color: [u8; 3], tone: SynthTone) -> Vec<u8> {
    let mut bytes = frame_skeleton(standard);
    bytes[PAYLOAD_MAGIC_RANGE].copy_from_slice(&SYNTH_MAGIC);
    bytes[PAYLOAD_COLOR_RANGE].copy_from_slice(&color);
    bytes[PAYLOAD_TONE_FREQ_RANGE].copy_from_slice(&tone.freq_hz.to_le_bytes());
    bytes[PAYLOAD_TONE_AMP_OFFSET] = tone.amplitude;
    bytes
}

/// Reads the audio tone a synthetic frame carries, or `None` when the frame
/// declares no synthetic tone — a dropout or raw DV. A synthetic frame with a
/// zero descriptor reads as [`SynthTone::SILENT`].
pub fn read_tone(frame: &[u8]) -> Option<SynthTone> {
    if frame.len() <= PAYLOAD_TONE_AMP_OFFSET
        || frame[0] != HEADER_SECTION_ID
        || frame[PAYLOAD_MAGIC_RANGE] != SYNTH_MAGIC
    {
        return None;
    }
    let freq_hz = u16::from_le_bytes([
        frame[PAYLOAD_TONE_FREQ_RANGE.start],
        frame[PAYLOAD_TONE_FREQ_RANGE.start + 1],
    ]);
    Some(SynthTone {
        freq_hz,
        amplitude: frame[PAYLOAD_TONE_AMP_OFFSET],
    })
}

/// Whether `bytes` carries this module's synthetic-fixture magic at all — a
/// solid-color [`SYNTH_MAGIC`] frame *or* a [`GAP_MAGIC`] dropout, either way
/// not real DV. This is the shared routing predicate the app-wired decoder
/// dispatchers ([`crate::dv::decoder::FullDvDecoder`],
/// [`crate::dv::audio::FullDvAudioDecoder`]) use to send a frame to the
/// minimal synthetic readers instead of the real DIF decoders; it is looser
/// than [`read_tone`]'s own check (which only recognizes [`SYNTH_MAGIC`],
/// since a dropout has no tone to read).
pub fn is_synthetic_frame(bytes: &[u8]) -> bool {
    bytes.len() >= PAYLOAD_MAGIC_RANGE.end
        && bytes[0] == HEADER_SECTION_ID
        && (bytes[PAYLOAD_MAGIC_RANGE] == SYNTH_MAGIC || bytes[PAYLOAD_MAGIC_RANGE] == GAP_MAGIC)
}

/// Encodes one synthetic dropout frame: a frame slot with no usable signal
/// (head clog, blank tape stretch), used to script signal loss in tests.
pub fn encode_dropout(standard: VideoStandard) -> DvFrame {
    let mut bytes = frame_skeleton(standard);
    bytes[PAYLOAD_MAGIC_RANGE].copy_from_slice(&GAP_MAGIC);
    DvFrame::new(bytes)
}

/// The colors of the bundled fixture clip: a short looping animation that makes
/// the preview visibly move. Both the fixture generator and the provider test
/// read this, so the committed `.dv` stays in step with what tests expect.
pub const FIXTURE_FRAMES: [[u8; 3]; 6] = [
    [0xC8, 0x28, 0x28], // red
    [0xC8, 0x80, 0x28], // orange
    [0xC8, 0xC8, 0x28], // yellow
    [0x28, 0xC8, 0x28], // green
    [0x28, 0x60, 0xC8], // blue
    [0x80, 0x28, 0xC8], // violet
];

/// The tone each fixture frame carries, so the preview's audio audibly tracks
/// the color animation on the real rig. Every frequency is a whole multiple of
/// the PAL frame rate (25 Hz), so each frame holds an integer number of cycles
/// and the tones meet click-free where frames join.
pub const FIXTURE_TONES_HZ: [u16; 6] = [300, 350, 400, 450, 500, 550];
/// Amplitude of the fixture tones (linear, below full scale for headroom).
pub const FIXTURE_TONE_AMPLITUDE: u8 = 180;

/// The recorded date/time every bundled fixture frame carries (issue #11) —
/// matches the Cassette panel example in the design doc.
pub const FIXTURE_RECORDED_DATETIME: RecordedDatetime = RecordedDatetime {
    year: 2003,
    month: 7,
    day: 14,
    hour: 21,
    minute: 30,
    second: 0,
};

/// Concatenates encoded (silent-audio) frames into a `.dv` byte clip.
pub fn clip(standard: VideoStandard, colors: &[[u8; 3]]) -> Vec<u8> {
    colors
        .iter()
        .flat_map(|&color| encode_frame(standard, color).as_bytes().to_vec())
        .collect()
}

/// Builds the bundled fixture clip: each [`FIXTURE_FRAMES`] color paired with
/// its [`FIXTURE_TONES_HZ`] tone and the fixed [`FIXTURE_RECORDED_DATETIME`],
/// so the fixture carries video, audio, and cassette metadata alike.
pub fn fixture_clip() -> Vec<u8> {
    FIXTURE_FRAMES
        .iter()
        .zip(FIXTURE_TONES_HZ)
        .flat_map(|(&color, freq_hz)| {
            encode_frame_with_datetime(
                VideoStandard::Pal,
                color,
                SynthTone {
                    freq_hz,
                    amplitude: FIXTURE_TONE_AMPLITUDE,
                },
                FIXTURE_RECORDED_DATETIME,
            )
            .as_bytes()
            .to_vec()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::{NTSC_FRAME_BYTES, PAL_FRAME_BYTES};

    #[test]
    fn geometry_constants_match_a_pal_frame() {
        assert_eq!(
            DIF_SEQUENCES_PAL * SEQUENCE_BYTES,
            PAL_FRAME_BYTES,
            "12 DIF sequences of 12000 B must total one 144000 B PAL frame",
        );
    }

    #[test]
    fn encoded_frame_has_the_standard_size_and_a_header_block_per_sequence() {
        for (standard, frame_bytes) in [
            (VideoStandard::Pal, PAL_FRAME_BYTES),
            (VideoStandard::Ntsc, NTSC_FRAME_BYTES),
        ] {
            let frame = encode_frame(standard, [10, 20, 30]);

            assert_eq!(frame.len(), frame_bytes);
            for seq in 0..standard.dif_sequences() {
                assert_eq!(
                    frame.as_bytes()[seq * SEQUENCE_BYTES],
                    HEADER_SECTION_ID,
                    "sequence {seq} must begin with a DIF header block",
                );
            }
        }
    }

    #[test]
    fn every_header_block_declares_the_standard_via_the_dsf_flag() {
        let pal = encode_frame(VideoStandard::Pal, [0, 0, 0]);
        let ntsc = encode_frame(VideoStandard::Ntsc, [0, 0, 0]);

        for seq in 0..VideoStandard::Pal.dif_sequences() {
            assert_eq!(
                pal.as_bytes()[seq * SEQUENCE_BYTES + DSF_BYTE_OFFSET] & DSF_PAL_BIT,
                DSF_PAL_BIT,
                "PAL header block {seq} must set the DSF bit",
            );
        }
        for seq in 0..VideoStandard::Ntsc.dif_sequences() {
            assert_eq!(
                ntsc.as_bytes()[seq * SEQUENCE_BYTES + DSF_BYTE_OFFSET] & DSF_PAL_BIT,
                0,
                "NTSC header block {seq} must clear the DSF bit",
            );
        }

        assert_eq!(VideoStandard::from_dsf(pal.as_bytes()), Some(VideoStandard::Pal));
        assert_eq!(VideoStandard::from_dsf(ntsc.as_bytes()), Some(VideoStandard::Ntsc));
    }

    #[test]
    fn payload_carries_the_magic_and_color_clear_of_the_dsf_byte() {
        let frame = encode_frame(VideoStandard::Pal, [1, 2, 3]);
        let bytes = frame.as_bytes();

        assert_eq!(&bytes[PAYLOAD_MAGIC_RANGE], &SYNTH_MAGIC);
        assert_eq!(&bytes[PAYLOAD_COLOR_RANGE], &[1, 2, 3]);
    }

    #[test]
    fn a_plain_frame_carries_silent_audio() {
        let frame = encode_frame(VideoStandard::Pal, [1, 2, 3]);

        assert_eq!(
            read_tone(frame.as_bytes()),
            Some(SynthTone::SILENT),
            "a frame encoded without audio declares a silent tone",
        );
    }

    #[test]
    fn a_frame_round_trips_its_audio_tone_alongside_its_color() {
        let tone = SynthTone {
            freq_hz: 440,
            amplitude: 200,
        };
        let frame = encode_frame_with_audio(VideoStandard::Pal, [1, 2, 3], tone);

        assert_eq!(
            &frame.as_bytes()[PAYLOAD_COLOR_RANGE],
            &[1, 2, 3],
            "the tone must not disturb the color it sits beside",
        );
        assert_eq!(read_tone(frame.as_bytes()), Some(tone));
    }

    #[test]
    fn non_synthetic_frames_declare_no_tone() {
        assert_eq!(
            read_tone(encode_dropout(VideoStandard::Pal).as_bytes()),
            None,
            "a dropout frame carries no audio tone",
        );
        assert_eq!(read_tone(&[0u8; 4]), None, "a stub too short declares nothing");
    }

    #[test]
    fn fixture_frames_each_carry_their_distinct_tone() {
        let clip = fixture_clip();

        for (n, &freq_hz) in FIXTURE_TONES_HZ.iter().enumerate() {
            let frame = &clip[n * PAL_FRAME_BYTES..(n + 1) * PAL_FRAME_BYTES];
            assert_eq!(
                read_tone(frame),
                Some(SynthTone {
                    freq_hz,
                    amplitude: FIXTURE_TONE_AMPLITUDE,
                }),
                "fixture frame {n} must carry its scripted tone",
            );
            assert_eq!(
                freq_hz % 25,
                0,
                "fixture tone {n} must be a whole multiple of the 25 Hz frame rate",
            );
        }
    }

    #[test]
    fn a_frame_encoded_with_a_datetime_round_trips_through_the_real_parser() {
        let frame = encode_frame_with_datetime(
            VideoStandard::Pal,
            [1, 2, 3],
            SynthTone::SILENT,
            FIXTURE_RECORDED_DATETIME,
        );

        assert_eq!(
            crate::dv::metadata::extract_recorded_datetime(&frame),
            Some(FIXTURE_RECORDED_DATETIME),
        );
    }

    #[test]
    fn a_frame_encoded_without_a_datetime_carries_no_recorded_datetime() {
        let frame = encode_frame_with_audio(VideoStandard::Pal, [1, 2, 3], SynthTone::SILENT);

        assert_eq!(crate::dv::metadata::extract_recorded_datetime(&frame), None);
    }

    #[test]
    fn a_datetime_frame_still_carries_its_own_color_and_tone() {
        let tone = SynthTone {
            freq_hz: 440,
            amplitude: 200,
        };
        let frame = encode_frame_with_datetime(
            VideoStandard::Pal,
            [9, 8, 7],
            tone,
            FIXTURE_RECORDED_DATETIME,
        );

        assert_eq!(&frame.as_bytes()[PAYLOAD_COLOR_RANGE], &[9, 8, 7]);
        assert_eq!(read_tone(frame.as_bytes()), Some(tone));
    }

    #[test]
    fn fixture_frames_each_carry_the_fixed_recorded_datetime() {
        let clip = fixture_clip();

        for n in 0..FIXTURE_FRAMES.len() {
            let frame = DvFrame::new(clip[n * PAL_FRAME_BYTES..(n + 1) * PAL_FRAME_BYTES].to_vec());
            assert_eq!(
                crate::dv::metadata::extract_recorded_datetime(&frame),
                Some(FIXTURE_RECORDED_DATETIME),
                "fixture frame {n} must carry the design doc's recorded datetime",
            );
        }
    }

    #[test]
    fn is_synthetic_frame_recognizes_both_solid_color_and_dropout_frames() {
        assert!(is_synthetic_frame(encode_frame(VideoStandard::Pal, [1, 2, 3]).as_bytes()));
        assert!(is_synthetic_frame(encode_dropout(VideoStandard::Pal).as_bytes()));
    }

    #[test]
    fn is_synthetic_frame_rejects_real_looking_dv_and_short_buffers() {
        assert!(!is_synthetic_frame(&[0u8; PAL_FRAME_BYTES]), "an all-zero frame carries no fixture magic");
        assert!(!is_synthetic_frame(&[0x1Fu8; 4]), "too short to hold the magic range");
    }

    #[test]
    fn dropout_frames_carry_the_gap_magic_at_the_standard_size() {
        for standard in [VideoStandard::Pal, VideoStandard::Ntsc] {
            let frame = encode_dropout(standard);

            assert_eq!(frame.len(), standard.frame_bytes());
            assert_eq!(&frame.as_bytes()[PAYLOAD_MAGIC_RANGE], &GAP_MAGIC);
            assert_eq!(
                VideoStandard::from_dsf(frame.as_bytes()),
                Some(standard),
                "a dropout frame still declares its standard",
            );
        }
    }

    #[test]
    fn clip_concatenates_one_frame_per_color() {
        let bytes = clip(VideoStandard::Pal, &[[1, 2, 3], [4, 5, 6]]);

        assert_eq!(bytes.len(), 2 * PAL_FRAME_BYTES);
        assert_eq!(&bytes[PAYLOAD_COLOR_RANGE], &[1, 2, 3], "frame 0 color");
        assert_eq!(
            &bytes[PAL_FRAME_BYTES + PAYLOAD_COLOR_RANGE.start
                ..PAL_FRAME_BYTES + PAYLOAD_COLOR_RANGE.end],
            &[4, 5, 6],
            "frame 1 color",
        );
    }
}
