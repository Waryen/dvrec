//! In-place MP4 timestamp patch (issue #11): stamps the cassette's recorded
//! date/time into a *finished* MP4's `mvhd`/`tkhd`/`mdhd` creation/modification
//! times.
//!
//! Media Foundation's Sink Writer always stamps these fields with wall-clock
//! "now" at finalize time, and there is no documented MF attribute to override
//! them — so instead of fighting the encoder, this module re-opens the file
//! after the sink has finalized it and overwrites the four-or-eight time
//! fields in place. Every other byte in the file — including every other
//! field of the boxes it touches — is left exactly as the sink wrote it: this
//! walks the ISO base media file format's box tree (`moov` → `mvhd`, each
//! `moov/trak` → `tkhd`, each `trak/mdia` → `mdhd`) purely to *locate* those
//! fields, and only ever performs same-width overwrites, never inserting,
//! removing, or resizing a box. That keeps the patch trivially safe: a
//! same-size overwrite of an already-valid field cannot desynchronize any
//! box's declared size or any offset table elsewhere in the file (`stco`
//! etc.), which is what makes rewriting a finished, playable MP4 in place
//! sound at all.
//!
//! Discovery (walking the box tree to find the fields to patch) is entirely
//! read-only and happens before any write. If it hits anything it doesn't
//! expect — no `moov`, a truncated or otherwise malformed box header, a box
//! that claims to run past the end of the file — the whole patch is abandoned
//! and the file is left byte-for-byte untouched; a best-effort metadata patch
//! must never be the thing that turns a successful recording into a corrupt
//! one.
//!
//! ## Timezone
//!
//! DV's REC DATE/REC TIME packs (IEC 61834-4) carry a wall-clock reading with
//! no reliable timezone — real camcorders leave the pack's DS/TM flag bits
//! inconsistent in practice, so [`super::super::metadata::RecordedDatetime`]
//! doesn't model a timezone at all. This module treats that wall-clock
//! reading as UTC when converting to the MP4/QuickTime epoch, the same
//! simplifying assumption implicit everywhere else the value is surfaced.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::super::metadata::RecordedDatetime;

/// Seconds from the MP4/QuickTime epoch (1904-01-01 00:00:00 UTC) to the Unix
/// epoch (1970-01-01 00:00:00 UTC): 66 years, including the 17 leap days at
/// 1904, 1908, ..., 1968 → 66×365 + 17 = 24107 days × 86400 s/day.
const MP4_EPOCH_UNIX_OFFSET_SECONDS: i64 = 2_082_844_800;

/// Converts a recorded datetime (treated as UTC — see the module doc) to
/// seconds since the MP4/QuickTime epoch. `None` for a date whose fields are
/// out of range, or that predates 1904 (impossible for any value
/// [`super::super::metadata::extract_recorded_datetime`] can produce, since
/// its two-digit year decode never yields a year before 1975, but guarded
/// here rather than assumed).
fn mp4_epoch_seconds(dt: RecordedDatetime) -> Option<u64> {
    let days = days_from_civil(dt.year as i64, dt.month as i64, dt.day as i64)?;
    let unix_seconds =
        days * 86_400 + dt.hour as i64 * 3600 + dt.minute as i64 * 60 + dt.second as i64;
    u64::try_from(unix_seconds + MP4_EPOCH_UNIX_OFFSET_SECONDS).ok()
}

/// Days since 1970-01-01 for a proleptic-Gregorian civil date. Howard
/// Hinnant's `days_from_civil` algorithm
/// (<http://howardhinnant.github.io/date_algorithms.html>, public domain):
/// shifts the year so March 1 is the start of the era (so the Feb 29 leap day
/// falls at the *end* of a year instead of complicating mid-year handling),
/// then counts whole 400/100/4/1-year cycles. `None` when `month`/`day` are
/// outside their calendar ranges (no attempt is made to validate day-of-month
/// against the specific month/leap-year — an out-of-range day is caught by
/// the 1..=31 bound, and any resulting slight overcount would just land on a
/// nonexistent date rather than corrupt an in-range one).
fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (month + 9) % 12; // [0, 11], Mar=0 .. Feb=11
    let doy = (153 * mp + 2) / 5 + day - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    Some(era * 146_097 + doe - 719_468)
}

/// One box's header, as much as this module ever needs: where its payload
/// starts and ends (absolute file offsets) and its 4-byte type. Box sizes are
/// read but never re-derived from `end - payload_start` for anything other
/// than bounds checks — this module never resizes a box.
struct BoxHeader {
    payload_start: u64,
    end: u64,
    kind: [u8; 4],
}

/// Reads the box header at `pos` (which must be `< limit`), handling the
/// 64-bit extended-size form (`size == 1`, an 8-byte size follows the type)
/// and the run-to-end-of-file form (`size == 0`). `None` for anything that
/// doesn't parse as a well-formed box fully contained in `[pos, limit)` —
/// truncated header, declared size smaller than the header itself, or a size
/// that would run past `limit`.
fn read_box_header(file: &mut File, pos: u64, limit: u64) -> Option<BoxHeader> {
    if pos + 8 > limit {
        return None;
    }
    file.seek(SeekFrom::Start(pos)).ok()?;
    let mut head = [0u8; 8];
    file.read_exact(&mut head).ok()?;
    let size32 = u32::from_be_bytes(head[0..4].try_into().unwrap());
    let mut kind = [0u8; 4];
    kind.copy_from_slice(&head[4..8]);
    let (payload_start, total_size) = match size32 {
        1 => {
            if pos + 16 > limit {
                return None;
            }
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext).ok()?;
            (pos + 16, u64::from_be_bytes(ext))
        }
        0 => (pos + 8, limit - pos),
        n => (pos + 8, n as u64),
    };
    let header_len = payload_start - pos;
    if total_size < header_len {
        return None;
    }
    let end = pos.checked_add(total_size)?;
    if end > limit {
        return None;
    }
    Some(BoxHeader {
        payload_start,
        end,
        kind,
    })
}

/// Scans the sibling boxes in `[start, limit)` for the first one of type
/// `kind`. `Ok(None)` when the range parses cleanly but no such box is
/// present (a perfectly normal shape — e.g. an audio-less recording's `trak`
/// has no need to be treated specially, and a `moov` some other muxer wrote
/// might simply lack one of these boxes). `Err(())` when a box header
/// anywhere in the scanned range fails to parse — the caller aborts the
/// entire patch on this, per the module's byte-identical-on-malformed-input
/// contract.
fn find_child(file: &mut File, start: u64, limit: u64, kind: &[u8; 4]) -> Result<Option<BoxHeader>, ()> {
    let mut pos = start;
    while pos < limit {
        let header = read_box_header(file, pos, limit).ok_or(())?;
        if &header.kind == kind {
            return Ok(Some(header));
        }
        pos = header.end;
    }
    Ok(None)
}

/// Where one box's `creation_time`/`modification_time` pair lives: the file
/// offset `creation_time` starts at (immediately after the 4-byte
/// version+flags field), and whether the pair is the 32-bit (version 0) or
/// 64-bit (version 1) form. `modification_time` always immediately follows
/// `creation_time`, same width — true of `mvhd`, `tkhd`, and `mdhd` alike.
struct TimeTarget {
    creation_time_offset: u64,
    is_64_bit: bool,
}

/// Reads `header`'s version byte and computes its [`TimeTarget`]. `Err(())`
/// when the box is too short to hold a version+flags field and a full
/// creation/modification pair at the claimed width — a malformed box, so the
/// caller aborts the whole patch rather than write past what was validated.
fn time_target(file: &mut File, header: &BoxHeader) -> Result<TimeTarget, ()> {
    if header.payload_start + 4 > header.end {
        return Err(());
    }
    file.seek(SeekFrom::Start(header.payload_start))
        .map_err(|_| ())?;
    let mut version_flags = [0u8; 4];
    file.read_exact(&mut version_flags).map_err(|_| ())?;
    let is_64_bit = version_flags[0] == 1;
    let width: u64 = if is_64_bit { 8 } else { 4 };
    let creation_time_offset = header.payload_start + 4;
    if creation_time_offset + 2 * width > header.end {
        return Err(());
    }
    Ok(TimeTarget {
        creation_time_offset,
        is_64_bit,
    })
}

/// Collects every `mvhd`/`tkhd`/`mdhd` [`TimeTarget`] under `moov`, or
/// `Err(())` if any box along the way fails to parse. A single pass over
/// `moov`'s direct children: `mvhd` is a target itself, and each `trak`'s
/// `tkhd` and `trak/mdia/mdhd` are found beneath it. Order within the
/// returned `Vec` follows file order, not any fixed mvhd-first convention —
/// [`write_time`] patches every target identically, so target order is
/// immaterial. Read-only: no write happens until every target across the
/// whole tree has been resolved, so a malformed box anywhere (even in a
/// second `trak` after a perfectly good first one) discards the *entire*
/// batch rather than leaving a half-patched file.
fn collect_targets(file: &mut File, moov: &BoxHeader) -> Result<Vec<TimeTarget>, ()> {
    let mut targets = Vec::new();
    let mut pos = moov.payload_start;
    while pos < moov.end {
        let header = read_box_header(file, pos, moov.end).ok_or(())?;
        if &header.kind == b"mvhd" {
            targets.push(time_target(file, &header)?);
        } else if &header.kind == b"trak" {
            if let Some(tkhd) = find_child(file, header.payload_start, header.end, b"tkhd")? {
                targets.push(time_target(file, &tkhd)?);
            }
            if let Some(mdia) = find_child(file, header.payload_start, header.end, b"mdia")? {
                if let Some(mdhd) = find_child(file, mdia.payload_start, mdia.end, b"mdhd")? {
                    targets.push(time_target(file, &mdhd)?);
                }
            }
        }
        pos = header.end;
    }
    Ok(targets)
}

/// Overwrites one target's `creation_time` and `modification_time` with
/// `epoch_seconds`, big-endian, at the target's fixed width. A version-0
/// (32-bit) target whose value doesn't fit in `u32` is an `Err` — the caller
/// pre-checks the fit across the whole batch ([`try_patch`]), so hitting it
/// here would be a logic error, and truncating would silently corrupt the
/// timestamp.
fn write_time(file: &mut File, target: &TimeTarget, epoch_seconds: u64) -> Result<(), ()> {
    file.seek(SeekFrom::Start(target.creation_time_offset))
        .map_err(|_| ())?;
    if target.is_64_bit {
        let bytes = epoch_seconds.to_be_bytes();
        file.write_all(&bytes).map_err(|_| ())?; // creation_time
        file.write_all(&bytes).map_err(|_| ())?; // modification_time, immediately after
    } else {
        let value = u32::try_from(epoch_seconds).map_err(|_| ())?;
        let bytes = value.to_be_bytes();
        file.write_all(&bytes).map_err(|_| ())?;
        file.write_all(&bytes).map_err(|_| ())?;
    }
    Ok(())
}

/// Patches `path`'s `mvhd`/`tkhd`/`mdhd` creation/modification times to
/// `datetime`, converted to the MP4 epoch. A best-effort, side-effect-only
/// operation: it must never be able to turn an already-finalized, playable
/// recording into a failed one, so it reports nothing to the caller and
/// never panics. No datetime to embed and no `moov` box (e.g.
/// [`super::FakeSink`]'s hardware-free `ftyp`-only test file) are expected,
/// silent no-ops. An *abort* — the file can't be reopened, a box is
/// malformed, or a 32-bit target can't hold the value — is logged, so a
/// production file that unexpectedly loses its cassette datetime is
/// diagnosable. Validation is all-or-nothing before any write; the writes
/// themselves are fixed-width in-place overwrites, so an OS-level failure
/// mid-batch (the one case that could leave the times inconsistent) cannot
/// corrupt the box structure.
pub(crate) fn patch_recorded_datetime(path: &Path, datetime: Option<RecordedDatetime>) {
    let Some(dt) = datetime else { return };
    let Some(epoch_seconds) = mp4_epoch_seconds(dt) else {
        return;
    };
    if try_patch(path, epoch_seconds).is_err() {
        eprintln!(
            "recording: could not embed the cassette datetime into {} — \
             the file is kept as finalized, without it",
            path.display(),
        );
    }
}

fn try_patch(path: &Path, epoch_seconds: u64) -> Result<(), ()> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|_| ())?;
    let file_len = file.metadata().map_err(|_| ())?.len();

    let Some(moov) = find_child(&mut file, 0, file_len, b"moov")? else {
        return Ok(()); // No moov: nothing to patch, e.g. the FakeSink stub.
    };
    // Everything up to here is read-only; nothing is written until every
    // target in the tree has resolved cleanly.
    let targets = collect_targets(&mut file, &moov)?;
    // All-or-nothing includes width: a value past 2040 overflows version-0
    // boxes, and MP4 muxers mix versions freely (a 64-bit mvhd next to a
    // 32-bit tkhd), so patching only the wide targets would stamp the file
    // with two contradictory times. Reachable: 2-digit years 40-74 decode
    // to 2040-2074 on a camcorder with a mis-set clock.
    if u32::try_from(epoch_seconds).is_err() && targets.iter().any(|target| !target.is_64_bit) {
        return Err(());
    }
    for target in &targets {
        write_time(&mut file, target, epoch_seconds)?;
    }
    Ok(())
}

/// Shared ISO-BMFF test fixture builders — an `mvhd`/`tkhd`/`mdhd` box tree
/// and the epoch constant one specific recorded datetime encodes to.
/// [`mp4_meta`](self)'s own tests exercise the box walker directly against
/// these fixtures; `recording`'s tests drive the *same* shape end to end
/// through [`super::super::Recorder`] and a fake sink. Both suites need
/// byte-identical fixtures — a divergence between two hand-maintained copies
/// would silently narrow what's actually being tested — so this is the one
/// place they're built.
#[cfg(test)]
pub(crate) mod test_support {
    /// Builds one ISO-BMFF box: a big-endian 4-byte size, the 4-byte type,
    /// then `payload`.
    pub(crate) fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let size = (8 + payload.len()) as u32;
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    /// A version-0 (32-bit) or version-1 (64-bit) time-header payload:
    /// version+flags, creation_time, modification_time, then `filler` zero
    /// bytes so the box is a plausible size (callers don't need those extra
    /// fields to be meaningful — this module never reads past
    /// modification_time).
    pub(crate) fn time_payload(
        version1: bool,
        creation: u64,
        modification: u64,
        filler: usize,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(if version1 { 1 } else { 0 });
        out.extend_from_slice(&[0, 0, 0]); // flags
        if version1 {
            out.extend_from_slice(&creation.to_be_bytes());
            out.extend_from_slice(&modification.to_be_bytes());
        } else {
            out.extend_from_slice(&(creation as u32).to_be_bytes());
            out.extend_from_slice(&(modification as u32).to_be_bytes());
        }
        out.extend(std::iter::repeat(0u8).take(filler));
        out
    }

    /// A minimal `ftyp` + `moov{mvhd, trak{tkhd, mdia{mdhd}}}` file, every
    /// time box at `version1`'s width, every creation/modification time set
    /// to `initial` (simulating whatever "now" the sink stamped at finalize).
    pub(crate) fn minimal_mp4(version1: bool, initial: u64) -> Vec<u8> {
        let ftyp = make_box(b"ftyp", b"mp42\0\0\0\0mp42isom");
        let mvhd = make_box(b"mvhd", &time_payload(version1, initial, initial, 80));
        let tkhd = make_box(b"tkhd", &time_payload(version1, initial, initial, 60));
        let mdhd = make_box(b"mdhd", &time_payload(version1, initial, initial, 4));
        let mdia = make_box(b"mdia", &mdhd);
        let trak = make_box(b"trak", &[tkhd, mdia].concat());
        let moov = make_box(b"moov", &[mvhd, trak].concat());
        [ftyp, moov].concat()
    }

    /// 2003-07-14 21:30:00 UTC in MP4/QuickTime epoch seconds — the datetime
    /// [`crate::dv::synth::FIXTURE_RECORDED_DATETIME`] carries. Hand-derived:
    /// 2003-07-14 is 12247 days after the Unix epoch (33 years incl. 8 leap
    /// years to 2003-01-01 = 12053 days, + 194 days to Jul 14). 12247 ×
    /// 86400 + 21×3600 + 30×60 = 1_058_218_200 Unix seconds. Adding the
    /// MP4↔Unix epoch offset (2_082_844_800 s, see
    /// [`super::MP4_EPOCH_UNIX_OFFSET_SECONDS`]) gives 3_141_063_000.
    /// Cross-checked against the well-known constant for 2000-01-01
    /// 00:00:00 UTC in the same epoch (3_029_529_600, widely published for
    /// the classic Mac/QuickTime epoch) via the same `days_from_civil` +
    /// offset formula.
    pub(crate) const SAMPLE_MP4_EPOCH_SECONDS: u64 = 3_141_063_000;
}

#[cfg(test)]
mod tests {
    use super::test_support::{make_box, minimal_mp4, time_payload, SAMPLE_MP4_EPOCH_SECONDS};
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
    fn mp4_epoch_seconds_matches_the_hand_derived_constant() {
        assert_eq!(mp4_epoch_seconds(sample()), Some(SAMPLE_MP4_EPOCH_SECONDS));
    }

    #[test]
    fn mp4_epoch_seconds_matches_the_well_known_y2k_constant() {
        let y2k = RecordedDatetime {
            year: 2000,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        };
        assert_eq!(mp4_epoch_seconds(y2k), Some(3_029_529_600));
    }

    /// Re-parses `bytes` (an in-memory copy of what's now on disk) and
    /// extracts every time box's `(creation_time, modification_time,
    /// is_64_bit)`, in `mvhd`, `tkhd`, `mdhd` order — a from-scratch,
    /// independent reader, not a reuse of the module's own writer, so the
    /// test actually proves the bytes are correct rather than merely
    /// self-consistent.
    fn read_back_times(bytes: &[u8]) -> Vec<(u64, u64, bool)> {
        fn box_at(bytes: &[u8], pos: usize) -> (usize, usize, &[u8; 4]) {
            let size = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let kind: &[u8; 4] = bytes[pos + 4..pos + 8].try_into().unwrap();
            (pos + 8, pos + size, kind)
        }
        fn read_time_box(bytes: &[u8], payload_start: usize) -> (u64, u64, bool) {
            let version1 = bytes[payload_start] == 1;
            let start = payload_start + 4;
            if version1 {
                let creation = u64::from_be_bytes(bytes[start..start + 8].try_into().unwrap());
                let modification =
                    u64::from_be_bytes(bytes[start + 8..start + 16].try_into().unwrap());
                (creation, modification, true)
            } else {
                let creation =
                    u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap()) as u64;
                let modification =
                    u32::from_be_bytes(bytes[start + 4..start + 8].try_into().unwrap()) as u64;
                (creation, modification, false)
            }
        }

        let mut results = Vec::new();
        // Skip ftyp, land on moov.
        let (_, ftyp_end, _) = box_at(bytes, 0);
        let (moov_payload, moov_end, kind) = box_at(bytes, ftyp_end);
        assert_eq!(kind, b"moov");

        let (mvhd_payload, mvhd_end, kind) = box_at(bytes, moov_payload);
        assert_eq!(kind, b"mvhd");
        results.push(read_time_box(bytes, mvhd_payload));

        let (trak_payload, _trak_end, kind) = box_at(bytes, mvhd_end);
        assert_eq!(kind, b"trak");
        assert!(mvhd_end <= moov_end);

        let (tkhd_payload, tkhd_end, kind) = box_at(bytes, trak_payload);
        assert_eq!(kind, b"tkhd");
        results.push(read_time_box(bytes, tkhd_payload));

        let (mdia_payload, _, kind) = box_at(bytes, tkhd_end);
        assert_eq!(kind, b"mdia");
        let (mdhd_payload, _, kind) = box_at(bytes, mdia_payload);
        assert_eq!(kind, b"mdhd");
        results.push(read_time_box(bytes, mdhd_payload));

        results
    }

    fn write_temp(bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("test.mp4");
        std::fs::write(&path, bytes).expect("write fixture");
        (dir, path)
    }

    #[test]
    fn patches_version_0_boxes_to_the_recorded_datetime() {
        let (_dir, path) = write_temp(&minimal_mp4(false, 0));

        patch_recorded_datetime(&path, Some(sample()));

        let bytes = std::fs::read(&path).unwrap();
        for (creation, modification, is_64_bit) in read_back_times(&bytes) {
            assert!(!is_64_bit);
            assert_eq!(creation, SAMPLE_MP4_EPOCH_SECONDS);
            assert_eq!(modification, SAMPLE_MP4_EPOCH_SECONDS);
        }
    }

    #[test]
    fn patches_version_1_boxes_to_the_recorded_datetime() {
        let (_dir, path) = write_temp(&minimal_mp4(true, 0));

        patch_recorded_datetime(&path, Some(sample()));

        let bytes = std::fs::read(&path).unwrap();
        for (creation, modification, is_64_bit) in read_back_times(&bytes) {
            assert!(is_64_bit);
            assert_eq!(creation, SAMPLE_MP4_EPOCH_SECONDS);
            assert_eq!(modification, SAMPLE_MP4_EPOCH_SECONDS);
        }
    }

    #[test]
    fn a_missing_datetime_leaves_the_file_untouched() {
        let original = minimal_mp4(false, 12345);
        let (_dir, path) = write_temp(&original);

        patch_recorded_datetime(&path, None);

        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn a_file_with_no_moov_is_left_untouched() {
        let original = make_box(b"ftyp", b"mp42\0\0\0\0mp42isom");
        let (_dir, path) = write_temp(&original);

        patch_recorded_datetime(&path, Some(sample()));

        assert_eq!(std::fs::read(&path).unwrap(), original, "no moov: skip gracefully");
    }

    #[test]
    fn a_truncated_moov_is_left_byte_identical() {
        // A moov box that declares a size running past the end of the file.
        let mut original = make_box(b"ftyp", b"mp42\0\0\0\0mp42isom");
        let mvhd = make_box(b"mvhd", &time_payload(false, 0, 0, 80));
        let mut moov = make_box(b"moov", &mvhd);
        // Inflate the declared size beyond the actual bytes present.
        let bogus_size = (moov.len() as u32) + 1000;
        moov[0..4].copy_from_slice(&bogus_size.to_be_bytes());
        original.extend_from_slice(&moov);
        let (_dir, path) = write_temp(&original);

        patch_recorded_datetime(&path, Some(sample()));

        assert_eq!(
            std::fs::read(&path).unwrap(),
            original,
            "a moov box overrunning the file must abort the whole patch, untouched",
        );
    }

    #[test]
    fn a_malformed_mvhd_aborts_the_whole_patch_leaving_the_file_untouched() {
        // mvhd's declared size is too small to even hold version+flags.
        let mut original = make_box(b"ftyp", b"mp42\0\0\0\0mp42isom");
        let mvhd = make_box(b"mvhd", &[0, 0]);
        // A well-formed trak sits right after — proving a malformed box
        // aborts the *entire* patch, not just the box it broke on.
        let tkhd = make_box(b"tkhd", &time_payload(false, 0, 0, 60));
        let mdhd = make_box(b"mdhd", &time_payload(false, 0, 0, 4));
        let mdia = make_box(b"mdia", &mdhd);
        let trak = make_box(b"trak", &[tkhd, mdia].concat());
        let moov_payload = [mvhd, trak].concat();
        let moov = make_box(b"moov", &moov_payload);
        original.extend_from_slice(&moov);
        let (_dir, path) = write_temp(&original);

        patch_recorded_datetime(&path, Some(sample()));

        assert_eq!(
            std::fs::read(&path).unwrap(),
            original,
            "a malformed mvhd must abort patching the whole file, even a well-formed trak after it",
        );
    }

    #[test]
    fn a_truncated_file_shorter_than_its_declared_box_is_left_untouched() {
        let full = minimal_mp4(false, 0);
        let truncated = full[..full.len() - 20].to_vec();
        let (_dir, path) = write_temp(&truncated);

        patch_recorded_datetime(&path, Some(sample()));

        assert_eq!(std::fs::read(&path).unwrap(), truncated);
    }

    #[test]
    fn a_datetime_beyond_year_2040_is_not_truncated_into_a_version_0_box() {
        // A version-0 (32-bit) box can't hold a time this far out; the target
        // must be skipped rather than silently wrapped.
        let far_future = RecordedDatetime {
            year: 2100,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        };
        let original = minimal_mp4(false, 12345);
        let (_dir, path) = write_temp(&original);

        patch_recorded_datetime(&path, Some(far_future));

        assert_eq!(
            std::fs::read(&path).unwrap(),
            original,
            "an out-of-range version-0 target is skipped, not truncated",
        );
    }

    #[test]
    fn a_datetime_overflowing_a_mixed_version_file_patches_nothing() {
        // Muxers mix widths freely (64-bit mvhd next to a 32-bit tkhd). A
        // value only the 64-bit targets can hold must abort the whole batch —
        // patching just the wide boxes would stamp two contradictory times.
        let far_future = RecordedDatetime {
            year: 2100,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        };
        let ftyp = make_box(b"ftyp", b"mp42\0\0\0\0mp42isom");
        let mvhd = make_box(b"mvhd", &time_payload(true, 12345, 12345, 80));
        let tkhd = make_box(b"tkhd", &time_payload(false, 12345, 12345, 60));
        let mdhd = make_box(b"mdhd", &time_payload(true, 12345, 12345, 4));
        let mdia = make_box(b"mdia", &mdhd);
        let trak = make_box(b"trak", &[tkhd, mdia].concat());
        let moov = make_box(b"moov", &[mvhd, trak].concat());
        let original = [ftyp, moov].concat();
        let (_dir, path) = write_temp(&original);

        patch_recorded_datetime(&path, Some(far_future));

        assert_eq!(
            std::fs::read(&path).unwrap(),
            original,
            "no target may be patched when any 32-bit target can't hold the value",
        );
    }
}
