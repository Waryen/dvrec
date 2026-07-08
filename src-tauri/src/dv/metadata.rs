//! Cassette metadata (issue #11): the original recording date/time a
//! camcorder embeds per frame as DV "pack" data — REC DATE (pack header
//! `0x62`) and REC TIME (pack header `0x63`) — in the SUBCODE and VAUX DIF
//! blocks of every DIF sequence (IEC 61834-4's SSYB/VAUX pack structure; the
//! pack byte layout below follows the widely-documented libdv/dvgrab
//! convention). Real camcorders repeat the same pack across many
//! SUBCODE/VAUX slots for ECC redundancy, so [`extract_recorded_datetime`]
//! scans every slot in the frame and keeps the first internally-consistent
//! pack of each type it finds.
//!
//! ## DIF block layout consulted
//!
//! Each 150-block DIF sequence opens with 1 header block, then 2 SUBCODE
//! blocks (block 1-2) and 3 VAUX blocks (block 3-5) ahead of audio/video. A
//! SUBCODE block is a 3-byte block ID followed by 6 "sync blocks" (SSYB) of
//! 8 bytes each — 3 reserved/ID bytes then a 5-byte pack. A VAUX block is a
//! 3-byte block ID followed by 15 five-byte packs.
//!
//! ## Pack byte layout (5 bytes: header, PC1, PC2, PC3, PC4)
//!
//! REC DATE (`0x62`): PC1 timezone/DS/TM flags (ignored), PC2 day (BCD, low
//! 6 bits), PC3 month (BCD, low 5 bits) + week-of-day (bits 5-7, ignored),
//! PC4 year (BCD, two digits — `>= 75` is 19xx, else 20xx).
//!
//! REC TIME (`0x63`): PC1 frames (BCD, low 6 bits — ignored, not modeled by
//! [`RecordedDatetime`]), PC2 seconds (BCD, low 7 bits), PC3 minutes (BCD,
//! low 7 bits), PC4 hours (BCD, low 6 bits).
//!
//! A BCD field reading all-ones is the standard's "no information" sentinel;
//! that, or a decoded value outside its valid range, invalidates the whole
//! pack instance rather than being trusted as data.

use super::synth::{DIF_BLOCK_BYTES, DIF_BLOCKS_PER_SEQUENCE};
use super::{DvFrame, VideoStandard};

/// The original recording date/time a camcorder embedded on the tape,
/// decoded from a frame's REC DATE + REC TIME packs. Both packs must be
/// present and individually valid — a bare date with no time (or vice
/// versa) is not modeled, since a partial cassette timestamp would be more
/// misleading than reporting no timestamp at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedDatetime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

const REC_DATE_PACK_HEADER: u8 = 0x62;
const REC_TIME_PACK_HEADER: u8 = 0x63;

const SEQUENCE_BYTES: usize = DIF_BLOCKS_PER_SEQUENCE * DIF_BLOCK_BYTES;

/// Block numbers (within a sequence) carrying SUBCODE / VAUX data.
const SUBCODE_BLOCKS: [usize; 2] = [1, 2];
const VAUX_BLOCKS: [usize; 3] = [3, 4, 5];

const SUBCODE_BLOCK_ID_BYTES: usize = 3;
const SSYBS_PER_SUBCODE_BLOCK: usize = 6;
const SSYB_BYTES: usize = 8;
/// Reserved/sync-ID bytes at the front of each sync block, before its
/// 5-byte pack.
const SSYB_ID_BYTES: usize = 3;

const VAUX_BLOCK_ID_BYTES: usize = 3;
const VAUX_PACKS_PER_BLOCK: usize = 15;

const PACK_BYTES: usize = 5;

/// Extracts the recorded date/time from a raw DV frame's REC DATE / REC TIME
/// packs, or `None` when either pack is missing or every occurrence found is
/// invalid. Absence is the *expected* case for most consumer tapes — this is
/// not an error, just a fact the DV stream doesn't carry.
pub fn extract_recorded_datetime(frame: &DvFrame) -> Option<RecordedDatetime> {
    let bytes = frame.as_bytes();
    let standard = VideoStandard::of_frame(frame)?;
    let mut date = None;
    let mut time = None;

    for seq in 0..standard.dif_sequences() {
        let seq_start = seq * SEQUENCE_BYTES;
        for pack in subcode_packs(bytes, seq_start) {
            scan_pack(pack, &mut date, &mut time);
        }
        for pack in vaux_packs(bytes, seq_start) {
            scan_pack(pack, &mut date, &mut time);
        }
        if date.is_some() && time.is_some() {
            break;
        }
    }

    let (year, month, day) = date?;
    let (hour, minute, second) = time?;
    Some(RecordedDatetime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

/// Every 5-byte pack slot in a sequence's two SUBCODE blocks.
fn subcode_packs(bytes: &[u8], seq_start: usize) -> impl Iterator<Item = &[u8]> {
    SUBCODE_BLOCKS.iter().flat_map(move |&block| {
        let block_start = seq_start + block * DIF_BLOCK_BYTES;
        (0..SSYBS_PER_SUBCODE_BLOCK).filter_map(move |i| {
            let pack_start = block_start + SUBCODE_BLOCK_ID_BYTES + i * SSYB_BYTES + SSYB_ID_BYTES;
            bytes.get(pack_start..pack_start + PACK_BYTES)
        })
    })
}

/// Every 5-byte pack slot in a sequence's three VAUX blocks.
fn vaux_packs(bytes: &[u8], seq_start: usize) -> impl Iterator<Item = &[u8]> {
    VAUX_BLOCKS.iter().flat_map(move |&block| {
        let block_start = seq_start + block * DIF_BLOCK_BYTES;
        (0..VAUX_PACKS_PER_BLOCK).filter_map(move |i| {
            let pack_start = block_start + VAUX_BLOCK_ID_BYTES + i * PACK_BYTES;
            bytes.get(pack_start..pack_start + PACK_BYTES)
        })
    })
}

/// Inspects one pack slot, filling `date`/`time` the first time each decodes
/// successfully. A slot that fails to decode leaves the corresponding output
/// untouched, so a later, valid repeat of the same pack type still counts.
fn scan_pack(
    pack: &[u8],
    date: &mut Option<(u16, u8, u8)>,
    time: &mut Option<(u8, u8, u8)>,
) {
    match pack[0] {
        REC_DATE_PACK_HEADER if date.is_none() => *date = decode_rec_date(pack),
        REC_TIME_PACK_HEADER if time.is_none() => *time = decode_rec_time(pack),
        _ => {}
    }
}

/// Decodes a REC DATE pack's PC2-PC4 into `(year, month, day)`, or `None`
/// when a field reports "no info" or decodes outside its valid range.
fn decode_rec_date(pack: &[u8]) -> Option<(u16, u8, u8)> {
    let day = decode_bcd_field(pack[2], 6)?;
    let month = decode_bcd_field(pack[3], 5)?;
    let year_2digit = decode_bcd_field(pack[4], 8)?;
    if !(1..=31).contains(&day) || !(1..=12).contains(&month) {
        return None;
    }
    let year = if year_2digit >= 75 {
        1900 + year_2digit as u16
    } else {
        2000 + year_2digit as u16
    };
    Some((year, month, day))
}

/// Decodes a REC TIME pack's PC2-PC4 into `(hour, minute, second)`, or
/// `None` when a field reports "no info" or decodes outside its valid
/// range.
fn decode_rec_time(pack: &[u8]) -> Option<(u8, u8, u8)> {
    let second = decode_bcd_field(pack[2], 7)?;
    let minute = decode_bcd_field(pack[3], 7)?;
    let hour = decode_bcd_field(pack[4], 6)?;
    if second > 59 || minute > 59 || hour > 23 {
        return None;
    }
    Some((hour, minute, second))
}

/// Decodes a two-digit BCD value packed into the low `bits` bits of `byte`
/// (tens digit in the field's upper nibble, units in the lower nibble — the
/// DV pack convention). A field reading all-ones is the standard's "no
/// information" sentinel and decodes to `None`, as does any nibble above 9 —
/// not a BCD digit, so the pack copy is corrupt and must not shadow the
/// valid ECC repeats elsewhere in the frame (see [`scan_pack`]'s
/// first-valid-wins latch).
fn decode_bcd_field(byte: u8, bits: u32) -> Option<u8> {
    let mask = ((1u16 << bits) - 1) as u8;
    let field = byte & mask;
    if field == mask {
        return None;
    }
    let tens = field >> 4;
    let units = field & 0x0F;
    if tens > 9 || units > 9 {
        return None;
    }
    Some(tens * 10 + units)
}

/// Encodes a two-digit decimal value (0-99) as a BCD byte: tens in the upper
/// nibble, units in the lower — the inverse of [`decode_bcd_field`].
fn encode_bcd_field(value: u8) -> u8 {
    ((value / 10) << 4) | (value % 10)
}

fn encode_rec_date_pack(dt: RecordedDatetime) -> [u8; PACK_BYTES] {
    [
        REC_DATE_PACK_HEADER,
        0x00, // PC1: timezone/DS/TM flags — not modeled, left clear.
        encode_bcd_field(dt.day),
        encode_bcd_field(dt.month),
        encode_bcd_field((dt.year % 100) as u8),
    ]
}

fn encode_rec_time_pack(dt: RecordedDatetime) -> [u8; PACK_BYTES] {
    [
        REC_TIME_PACK_HEADER,
        0x00, // PC1: frames — not modeled, left clear.
        encode_bcd_field(dt.second),
        encode_bcd_field(dt.minute),
        encode_bcd_field(dt.hour),
    ]
}

/// Embeds `dt`'s REC DATE / REC TIME packs into sequence 0 of a frame's raw
/// bytes, at the first SUBCODE sync block and the first VAUX pack slot —
/// enough for [`extract_recorded_datetime`] to find them. Real tape repeats
/// the packs far more redundantly for ECC; the synthetic writer
/// ([`crate::dv::synth`]) only needs the one occurrence a test can assert
/// against. `bytes` must be a full-size raw DV frame (any standard).
pub(crate) fn write_recorded_datetime(bytes: &mut [u8], dt: RecordedDatetime) {
    // Sequence 0, SUBCODE block 1, sync block 0.
    let date_pack_start = DIF_BLOCK_BYTES + SUBCODE_BLOCK_ID_BYTES + SSYB_ID_BYTES;
    bytes[date_pack_start..date_pack_start + PACK_BYTES]
        .copy_from_slice(&encode_rec_date_pack(dt));

    // Sequence 0, VAUX block 3, pack slot 0.
    let time_pack_start = 3 * DIF_BLOCK_BYTES + VAUX_BLOCK_ID_BYTES;
    bytes[time_pack_start..time_pack_start + PACK_BYTES]
        .copy_from_slice(&encode_rec_time_pack(dt));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RecordedDatetime {
        RecordedDatetime {
            year: 2003,
            month: 7,
            day: 14,
            hour: 21,
            minute: 30,
            second: 0,
        }
    }

    #[test]
    fn bcd_field_reads_tens_and_units() {
        assert_eq!(decode_bcd_field(0x21, 6), Some(21));
        assert_eq!(decode_bcd_field(0x00, 7), Some(0));
    }

    #[test]
    fn bcd_field_reports_no_info_for_an_all_ones_field() {
        assert_eq!(decode_bcd_field(0xFF, 8), None, "a full all-ones byte is no info");
        assert_eq!(
            decode_bcd_field(0x3F, 6),
            None,
            "all-ones within a masked field is no info even with untouched high bits",
        );
    }

    #[test]
    fn bcd_field_rejects_non_bcd_nibbles_as_corrupt() {
        // 0x2F: units nibble 15 — a single flipped bit away from 0x2x, and
        // decoding it as 2*10+15=35 would pass a seconds range check.
        assert_eq!(decode_bcd_field(0x2F, 7), None);
        // 0x1A: units nibble 10 — would fabricate day 20 from a corrupt 0x14.
        assert_eq!(decode_bcd_field(0x1A, 6), None);
        // 0xA1: tens nibble 10 in a full-width field.
        assert_eq!(decode_bcd_field(0xA1, 8), None);
    }

    #[test]
    fn rec_date_pack_decodes_the_documented_fixture_date() {
        let pack = [0x62, 0x00, 0x14, 0x07, 0x03];
        assert_eq!(decode_rec_date(&pack), Some((2003, 7, 14)));
    }

    #[test]
    fn rec_date_pack_maps_the_two_digit_year_across_the_y2k_boundary() {
        let pack_75 = [0x62, 0x00, 0x01, 0x01, 0x75];
        let pack_74 = [0x62, 0x00, 0x01, 0x01, 0x74];
        assert_eq!(decode_rec_date(&pack_75).map(|(y, _, _)| y), Some(1975));
        assert_eq!(decode_rec_date(&pack_74).map(|(y, _, _)| y), Some(2074));
    }

    #[test]
    fn rec_date_pack_with_a_no_info_day_decodes_to_none() {
        let pack = [0x62, 0x00, 0x3F, 0x07, 0x03];
        assert_eq!(decode_rec_date(&pack), None);
    }

    #[test]
    fn rec_date_pack_rejects_an_out_of_range_month() {
        let pack = [0x62, 0x00, 0x14, 0x13, 0x03]; // month field decodes to 13
        assert_eq!(decode_rec_date(&pack), None);
    }

    #[test]
    fn rec_time_pack_decodes_hours_minutes_seconds() {
        let pack = [0x63, 0x00, 0x00, 0x30, 0x21];
        assert_eq!(decode_rec_time(&pack), Some((21, 30, 0)));
    }

    #[test]
    fn rec_time_pack_with_a_no_info_hour_decodes_to_none() {
        let pack = [0x63, 0x00, 0x00, 0x30, 0x3F];
        assert_eq!(decode_rec_time(&pack), None);
    }

    #[test]
    fn extract_recorded_datetime_finds_packs_written_by_write_recorded_datetime() {
        let mut bytes = vec![0u8; VideoStandard::Pal.frame_bytes()];
        write_recorded_datetime(&mut bytes, sample());
        let frame = DvFrame::new(bytes);

        assert_eq!(extract_recorded_datetime(&frame), Some(sample()));
    }

    #[test]
    fn extract_recorded_datetime_is_none_without_any_packs() {
        let frame = DvFrame::new(vec![0u8; VideoStandard::Pal.frame_bytes()]);
        assert_eq!(extract_recorded_datetime(&frame), None);
    }

    #[test]
    fn extract_recorded_datetime_is_none_for_a_torn_frame() {
        let frame = DvFrame::new(vec![0u8; 1000]);
        assert_eq!(
            extract_recorded_datetime(&frame),
            None,
            "a frame too short to be a real DV standard carries no locatable packs",
        );
    }

    #[test]
    fn extract_recorded_datetime_requires_both_the_date_and_time_pack() {
        let mut bytes = vec![0u8; VideoStandard::Pal.frame_bytes()];
        let date_pack_start = DIF_BLOCK_BYTES + SUBCODE_BLOCK_ID_BYTES + SSYB_ID_BYTES;
        bytes[date_pack_start..date_pack_start + PACK_BYTES]
            .copy_from_slice(&encode_rec_date_pack(sample()));
        let frame = DvFrame::new(bytes);

        assert_eq!(
            extract_recorded_datetime(&frame),
            None,
            "a date with no time pack must not be reported as a partial timestamp",
        );
    }

    #[test]
    fn extract_recorded_datetime_ignores_a_no_info_pack_and_reports_absence() {
        let mut bytes = vec![0u8; VideoStandard::Pal.frame_bytes()];
        write_recorded_datetime(&mut bytes, sample());
        // Stomp the date pack's day field (PC2) with the "no info" sentinel.
        let day_offset = DIF_BLOCK_BYTES + SUBCODE_BLOCK_ID_BYTES + SSYB_ID_BYTES + 2;
        bytes[day_offset] = 0xFF;
        let frame = DvFrame::new(bytes);

        assert_eq!(
            extract_recorded_datetime(&frame),
            None,
            "a corrupted/no-info pack must not be reported as a recorded datetime",
        );
    }

    #[test]
    fn serializes_camel_case_for_the_frontend() {
        assert_eq!(
            serde_json::to_value(sample()).expect("serializable"),
            serde_json::json!({
                "year": 2003, "month": 7, "day": 14,
                "hour": 21, "minute": 30, "second": 0
            }),
        );
    }
}
