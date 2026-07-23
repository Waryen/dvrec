//! Recording: encoding the captured stream to a local MP4 file (issue #8).
//!
//! Recording tees off the *same* decoded frames the preview renders — one
//! decode, two consumers (ADR-0004). It cannot open a second reader over the
//! DV source: the source is single and lives inside the preview pipeline, so a
//! second reader would steal frames from the preview. Instead a [`RecordingSink`]
//! is *attached* to the running pipeline, and the one decode call site
//! ([`crate::dv::preview::PreviewController::next_event`]) writes each decoded
//! [`RgbImage`]/[`AudioFrame`] to the sink before handing the same frame on to
//! the preview.
//!
//! ## Seam
//!
//! [`RecordingSink`] is the platform-neutral port: it takes decoded pixels and
//! PCM and produces a playable file. The production implementation muxes H.264
//! and AAC into MP4 through Media Foundation (ADR-0004) and is Windows-only
//! ([`media_foundation`]); tests drive a fake sink through the real paced
//! stream loop, so every behaviour except the MF encoder itself is verified
//! hardware-free on any platform.
//!
//! ## Lifecycle & status
//!
//! `start` validates and claims the destination, builds a sink from the
//! injected factory, and attaches it to the pipeline — which requires the
//! preview (capture) stream to be running, because recording rides on the
//! frames the preview is already pulling. `stop` detaches and finalizes the
//! sink into a complete file. A deterministic teardown (stop_preview, a source
//! change or loss) finalizes the recording explicitly, so it never silently
//! rides across a preview restart; a streaming loop's own exit finalizes only
//! while it still owns the current generation, so a stale detached loop can't
//! finalize its successor's recording. Transitions cross to the UI as
//! [`RecordingStatusEvent`] over a Tauri `Channel`.
//!
//! ## Pause / resume (issue #9)
//!
//! Pausing does not stop the tee — the pipeline keeps decoding and pumping
//! frames through [`Recorder::write`] exactly as before — it makes each write
//! a no-op that neither reaches the sink nor advances either timestamp
//! counter. Because both output clocks are counter-derived (video: frame index
//! × interval; audio: cumulative samples ÷ sample rate), the next frame
//! written after a resume lands on the next contiguous grid slot with no
//! bookkeeping of wall-clock time and no gap or overlap in the file.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::audio::{AudioFrame, AUDIO_SAMPLE_RATE};
use super::decoder::RgbImage;
use super::metadata::RecordedDatetime;
use super::VideoStandard;

#[cfg(windows)]
mod media_foundation;
mod mp4_meta;

/// Platform-neutral recording port: consumes decoded frames and produces a
/// playable file. Kept minimal and object-safe so the pipeline can hold a
/// `Box<dyn RecordingSink>` and tests can substitute a fake.
///
/// `begin` is called once, lazily, when the first frame to record arrives — the
/// frame's geometry and video standard (fixing the encoder's frame size and
/// rate) are only known then, and the standard is classified off the *decoded*
/// image (`VideoStandard::of_image`) rather than assumed from the raw frame's
/// byte length, so the sink stays correct even for a decoder that fell back to
/// a default geometry. Timestamps are wall-clock offsets from the first frame: video from the
/// frame index × the pinned standard's interval, audio from the cumulative PCM
/// actually written (samples ÷ sample rate), so the two clocks stay exact
/// independently rather than sharing the video grid (which would drift on NTSC,
/// whose constant per-frame audio buffer does not match its frame interval).
pub trait RecordingSink: Send {
    /// Opens the output and configures the encoder for `image`'s geometry.
    fn begin(&mut self, path: &Path, image: &RgbImage, standard: VideoStandard)
        -> Result<(), String>;
    /// Encodes one decoded video frame at `timestamp` from the start.
    fn write_video(&mut self, image: &RgbImage, timestamp: Duration) -> Result<(), String>;
    /// Muxes one frame-worth of PCM at `timestamp` from the start.
    fn write_audio(&mut self, audio: &AudioFrame, timestamp: Duration) -> Result<(), String>;
    /// Finalizes the container into a complete, playable file.
    fn finish(&mut self) -> Result<(), String>;
}

/// Builds recording sinks. Injected so tests substitute a fake for the real
/// (Windows-only) Media Foundation sink; the production factory is
/// [`ProductionSinkFactory`].
pub trait RecordingSinkFactory: Send + Sync {
    fn create_sink(&self) -> Result<Box<dyn RecordingSink>, String>;
}

/// The production factory: a Media Foundation MP4 sink on Windows (ADR-0004),
/// and a clear "unsupported" error everywhere else — recording is the one core
/// capability with no hardware-free implementation.
pub struct ProductionSinkFactory;

impl RecordingSinkFactory for ProductionSinkFactory {
    fn create_sink(&self) -> Result<Box<dyn RecordingSink>, String> {
        #[cfg(windows)]
        {
            Ok(Box::new(media_foundation::MediaFoundationSink::new()))
        }
        #[cfg(not(windows))]
        {
            Err("recording is only supported on Windows".to_string())
        }
    }
}

/// Why a recording finalized cleanly (issue #36): the user (or a deterministic
/// teardown) stopped it, or the deck stopped itself at the end of the tape.
/// Serializes as `"manual"` / `"endOfTape"`, so the UI can distinguish an
/// auto-stop ("Tape ended — recording saved") from a stop the user asked for.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    /// The user pressed Stop, or a deterministic teardown (preview stop, source
    /// change/loss) closed the recording out.
    Manual,
    /// The deck stopped on its own with the recording still running — the tape
    /// reached its end (issue #36).
    EndOfTape,
}

/// A UI-facing recording transition, pushed over the status channel. Serializes
/// as `{"state":"recording","path":…}` / `{"state":"paused","path":…}` /
/// `{"state":"stopped","path":…,"reason":…}` / `{"state":"error","message":…}`.
/// Resuming from a pause re-emits `Recording`, not a distinct "resumed" event —
/// from the UI's perspective a resumed recording is simply recording again.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum RecordingStatusEvent {
    /// Recording has begun (or resumed); the file is being written to `path`.
    Recording { path: String },
    /// Recording is paused: frames arriving on the tee are being skipped, not
    /// written to `path`.
    Paused { path: String },
    /// Recording finalized cleanly (explicit stop, stream teardown, or the deck
    /// reaching the end of the tape — see [`StopReason`]).
    Stopped { path: String, reason: StopReason },
    /// Recording failed and was abandoned mid-stream.
    Error { message: String },
}

/// The result `stop_recording` returns to its caller: where the finished file
/// landed. camelCase for the UI.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecordingOutcome {
    pub path: String,
}

/// Whether a recording is currently in progress, for the `recording_state`
/// query. Serializes as `"idle"` / `"recording"` / `"paused"`.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RecordingLifecycle {
    Idle,
    Recording,
    Paused,
}

/// A snapshot of the recording lifecycle, so the UI can render the right state
/// on load. camelCase for the UI.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecordingSnapshot {
    pub state: RecordingLifecycle,
    pub path: Option<String>,
    /// The actual recorded duration so far, in milliseconds (issue #10). Zero
    /// while idle. Because `video_frame_index` does not advance while paused
    /// or during signal loss (see [`Recorder::recorded_duration`]), this
    /// already excludes paused time — no separate bookkeeping is needed.
    pub recorded_ms: u64,
}

/// Emits recording status transitions to the UI. Boxed so the pipeline can hold
/// it without a Tauri dependency; production wires it to a `Channel`.
pub type RecordingStatusEmit = Box<dyn FnMut(RecordingStatusEvent) + Send>;

/// The standard and geometry a recording is pinned to, fixed at `begin` from
/// the first frame. The encoder is configured once for these; a later frame
/// that disagrees (a mid-recording source/standard change) cannot be muxed into
/// the same file, so the recording ends on the error path rather than feeding
/// the encoder wrong-size buffers or retroactively rescaling past timestamps.
#[derive(Clone, Copy)]
struct Pinned {
    standard: VideoStandard,
    width: usize,
    height: usize,
}

/// An attached recording session, driven by the pipeline's decode loop. Owns
/// the sink, pins the standard/geometry at `begin`, tracks the video frame
/// index and the cumulative audio PCM written (the two independent timestamp
/// clocks), and carries the status emitter so the loop can report
/// teardown/failure without threading a channel through every call.
///
/// Pause/resume (issue #9) is count-based, not wall-clock based: a paused
/// recorder simply skips the write for every frame the tee offers it, without
/// advancing `video_frame_index` or `audio_samples_written`. Since both output
/// timestamps are derived from those counters (index × frame interval; samples
/// ÷ sample rate — see [`Recorder::write_inner`]), the next frame written after
/// a resume lands on the very next contiguous grid slot. Paused wall-clock time
/// is excluded from the file with no bookkeeping of its own, and there is no
/// gap or overlap at the seam.
pub(crate) struct Recorder {
    sink: Box<dyn RecordingSink>,
    path: PathBuf,
    /// `None` until the first frame opens the sink; `Some` fixes what every
    /// later frame must match. Doubles as the "any frame written yet?" flag.
    pinned: Option<Pinned>,
    video_frame_index: u64,
    /// Stereo sample-frames (per channel) muxed so far, for the audio clock.
    audio_samples_written: u64,
    /// While `true`, `write` is a no-op: frames are consumed without touching
    /// the sink or either counter (see the struct doc for why this is enough).
    paused: bool,
    emit: RecordingStatusEmit,
    /// The cassette's recorded date/time (issue #11) for the *start* of the
    /// captured footage: seeded at attach with the value the preview session
    /// had already detected, or latched by [`Recorder::write`] from the first
    /// unpaused frame that carries valid packs. Once set it never changes —
    /// a tape's packs advance with the footage, so following them (or reading
    /// the session's live value at finish) would stamp the file with the time
    /// of its *last* frame, off by the whole capture duration. Convention
    /// (dvgrab, WinDV): the first captured frame's datetime.
    recorded_datetime: Option<RecordedDatetime>,
}

impl Recorder {
    pub(crate) fn new(
        sink: Box<dyn RecordingSink>,
        path: PathBuf,
        emit: RecordingStatusEmit,
        recorded_datetime: Option<RecordedDatetime>,
    ) -> Self {
        Recorder {
            sink,
            path,
            pinned: None,
            video_frame_index: 0,
            audio_samples_written: 0,
            paused: false,
            emit,
            recorded_datetime,
        }
    }

    /// The path being recorded to, for the lifecycle snapshot.
    pub(crate) fn path(&self) -> String {
        self.path.display().to_string()
    }

    /// Announces that recording has begun (emitted once, at attach time).
    pub(crate) fn announce(&mut self) {
        (self.emit)(RecordingStatusEvent::Recording {
            path: self.path.display().to_string(),
        });
    }

    /// Whether the recorder is currently paused (issue #9).
    pub(crate) fn is_paused(&self) -> bool {
        self.paused
    }

    /// The actual recorded duration so far (issue #10): `video_frame_index ×
    /// the pinned standard's frame_interval`, or [`Duration::ZERO`] before the
    /// first frame is written (`pinned` is `None`). Because the index does not
    /// advance while paused or during signal loss, this already is the
    /// recorded duration excluding paused time — no wall-clock bookkeeping is
    /// needed, mirroring how the video timestamps ride the same grid.
    pub(crate) fn recorded_duration(&self) -> Duration {
        match self.pinned {
            Some(pinned) => pinned.standard.frame_interval() * self.video_frame_index as u32,
            None => Duration::ZERO,
        }
    }

    /// Sets the paused flag directly, with no status emission. Kept alongside
    /// [`Recorder::pause`]/[`Recorder::resume`] (which do emit) for tests and
    /// callers that manage their own status announcements.
    pub(crate) fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Pauses the recording and announces the transition. The flag flips and
    /// the status is emitted together so a caller holding the recording lock
    /// (see [`crate::dv::preview::PreviewController::pause_recording`]) does it
    /// in one call, mirroring [`Recorder::announce`].
    pub(crate) fn pause(&mut self) {
        self.set_paused(true);
        (self.emit)(RecordingStatusEvent::Paused {
            path: self.path.display().to_string(),
        });
    }

    /// Resumes a paused recording and re-announces `Recording` — there is no
    /// distinct "resumed" event; from the UI's perspective a resumed recording
    /// is simply recording again.
    pub(crate) fn resume(&mut self) {
        self.set_paused(false);
        (self.emit)(RecordingStatusEvent::Recording {
            path: self.path.display().to_string(),
        });
    }

    /// Tees one decoded frame into the sink. While paused, the frame is
    /// consumed as a no-op — neither the sink nor either timestamp counter is
    /// touched (see the struct doc for why that alone implements pause/resume).
    /// Otherwise, on the first frame it lazily opens the sink at the frame's
    /// geometry, pinning the standard. A write failure (encoder error, or a
    /// later frame whose standard/geometry no longer matches the pinned one)
    /// ends the recording: the error is surfaced and [`ControlFlow::Break`]
    /// tells the caller to detach this recorder and finalize it *outside the
    /// lock* via [`Recorder::abandon`] — the blocking sink finalize must never
    /// run under a lock the IPC commands take. Signal loss never reaches here —
    /// the decode loop only tees actual frames — so recording simply skips
    /// dropouts.
    pub(crate) fn write(
        &mut self,
        image: &RgbImage,
        audio: &AudioFrame,
        standard: VideoStandard,
        datetime: Option<RecordedDatetime>,
    ) -> ControlFlow<()> {
        if self.paused {
            return ControlFlow::Continue(());
        }
        // Latch the footage's starting datetime from the first unpaused frame
        // that carries one (see the field doc). The paused guard above keeps
        // a pause-spanning tape stretch — footage that is *not* in the file —
        // from supplying it.
        if self.recorded_datetime.is_none() {
            self.recorded_datetime = datetime;
        }
        match self.write_inner(image, audio, standard) {
            Ok(()) => ControlFlow::Continue(()),
            Err(message) => {
                (self.emit)(RecordingStatusEvent::Error { message });
                ControlFlow::Break(())
            }
        }
    }

    fn write_inner(
        &mut self,
        image: &RgbImage,
        audio: &AudioFrame,
        standard: VideoStandard,
    ) -> Result<(), String> {
        match self.pinned {
            Some(pinned) => {
                if pinned.standard != standard
                    || pinned.width != image.width
                    || pinned.height != image.height
                {
                    return Err(format!(
                        "the capture standard or geometry changed mid-recording \
                         ({}×{} {} → {}×{} {}); the recording was ended to keep the file intact",
                        pinned.width,
                        pinned.height,
                        pinned.standard.label(),
                        image.width,
                        image.height,
                        standard.label(),
                    ));
                }
            }
            None => {
                self.sink.begin(&self.path, image, standard)?;
                self.pinned = Some(Pinned {
                    standard,
                    width: image.width,
                    height: image.height,
                });
            }
        };
        // Video rides the pinned frame grid: index × the pinned standard's
        // interval, so a later frame can never retroactively rescale past
        // sample times. `pinned` is `Some` at this point (set above if this is
        // the first frame), so this is exactly `recorded_duration()`'s formula
        // — reuse it instead of re-deriving it.
        let video_timestamp = self.recorded_duration();
        self.sink.write_video(image, video_timestamp)?;
        // Audio rides the PCM it has actually written, independent of the video
        // clock. Each NTSC buffer carries a constant 1602 samples (33.375 ms),
        // which does not match the 33.3667 ms frame interval; deriving audio
        // time from the video index would drift ~0.9 s/hour and overlap sample
        // times. Cumulative samples ÷ sample rate is exact per buffer.
        let audio_timestamp = Duration::from_nanos(
            self.audio_samples_written * 1_000_000_000 / AUDIO_SAMPLE_RATE as u64,
        );
        self.sink.write_audio(audio, audio_timestamp)?;
        self.audio_samples_written += audio.frame_count() as u64;
        self.video_frame_index += 1;
        Ok(())
    }

    /// Finalizes the recording on an explicit stop or a clean teardown, emitting
    /// the terminal status. A clean finish reports `stopped` (carrying `reason`,
    /// so the UI can tell a user Stop from an end-of-tape auto-stop — issue #36)
    /// and returns the path. If *no* frame was ever captured (the sink never
    /// opened), the file is only the claimed placeholder — remove it and report
    /// `error`, not a phantom `Saved as` for a file that has no recording in it.
    /// A failed finalize reports `error` and returns it, so `stop_recording`
    /// surfaces the failure to its caller.
    pub(crate) fn finish(mut self, reason: StopReason) -> Result<String, String> {
        let display_path = self.path.display().to_string();
        if self.pinned.is_none() {
            let _ = self.sink.finish();
            let _ = std::fs::remove_file(&self.path);
            let message =
                "recording stopped before any frames were captured — no file was written"
                    .to_string();
            (self.emit)(RecordingStatusEvent::Error {
                message: message.clone(),
            });
            return Err(message);
        }
        match self.sink.finish() {
            Ok(()) => {
                // Embed the cassette's recorded date/time (issue #11) into the
                // now-finalized file, *after* the sink's own finalize — the
                // sink's mvhd/tkhd/mdhd timestamps are only valid (and only
                // exist) once it has written them. This runs uniformly on
                // every platform and every sink: `patch_recorded_datetime` is
                // a no-op that leaves the file untouched when there is no
                // datetime to embed or the file has no moov box (e.g. the
                // hardware-free FakeSink's minimal test stub), so it can never
                // turn this successful finalize into a failure.
                mp4_meta::patch_recorded_datetime(&self.path, self.recorded_datetime);
                (self.emit)(RecordingStatusEvent::Stopped {
                    path: display_path.clone(),
                    reason,
                });
                Ok(display_path)
            }
            Err(message) => {
                (self.emit)(RecordingStatusEvent::Error {
                    message: message.clone(),
                });
                Err(message)
            }
        }
    }

    /// Closes a recording that has already failed and reported its error: the
    /// sink is finalized best-effort (a partial file is still closed) with no
    /// further status. Called by the tee *after* dropping the recording lock,
    /// so the blocking mux finalize does not stall the IPC commands. If nothing
    /// was ever written, the claimed placeholder is removed too. A salvaged
    /// partial file still gets its cassette datetime (issue #11) — it holds
    /// real footage, and must not sort under the capture wall-clock while its
    /// cleanly-stopped siblings from the same tape sort under the tape date.
    pub(crate) fn abandon(mut self) {
        let _ = self.sink.finish();
        if self.pinned.is_none() {
            let _ = std::fs::remove_file(&self.path);
        } else {
            mp4_meta::patch_recorded_datetime(&self.path, self.recorded_datetime);
        }
    }
}

/// Characters a file name may not contain: the path separators and the
/// characters Windows forbids in a file name. The app records on Windows, so we
/// reject the Windows-illegal set everywhere for a consistent, portable name.
const ILLEGAL_NAME_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// The extension every recording is written with.
const OUTPUT_EXTENSION: &str = ".mp4";

/// Validates the destination folder and file name, then *claims* the final
/// output path (`destination_folder / file_name.mp4`) by creating it eagerly,
/// returning a clear message for every rejection the UI can show. Rejects: a
/// missing / non-directory destination; an empty name; a name carrying a path
/// separator or other illegal character; a name whose target file already
/// exists (never overwrites — duplicate names are the caller's to resolve); and
/// a destination the OS refuses to write. The `.mp4` extension is appended, but
/// not doubled if the user already typed it.
///
/// The claim (`create_new`) is the authority on writability and duplicates: the
/// OS is the real validator, which is correct on Windows ACLs where a folder's
/// `FILE_ATTRIBUTE_READONLY` bit is routinely set on perfectly-writable user
/// folders and does not prevent file creation. Claiming eagerly also closes a
/// TOCTOU hole: the Media Foundation sink opens the file lazily at the first
/// frame (truncating whatever is there), so a file that appears during a
/// signal-loss stretch would otherwise be destroyed — holding the placeholder
/// from the start reserves the name for our recording.
pub fn resolve_output_path(destination_folder: &str, file_name: &str) -> Result<PathBuf, String> {
    let folder = Path::new(destination_folder);
    let metadata = std::fs::metadata(folder).map_err(|_| {
        format!("destination folder does not exist: {destination_folder}")
    })?;
    if !metadata.is_dir() {
        return Err(format!("destination is not a folder: {destination_folder}"));
    }
    // On Unix the mode bits are a reliable, uid-independent signal, so a `0o555`
    // folder is refused up front (this also keeps the read-only test
    // deterministic under root, where the create probe below would succeed).
    // On Windows `readonly()` reads `FILE_ATTRIBUTE_READONLY`, a false positive
    // on ordinary user folders — there the eager claim is the only judge.
    #[cfg(unix)]
    if metadata.permissions().readonly() {
        return Err(format!(
            "destination folder is not writable: {destination_folder}"
        ));
    }

    let trimmed = file_name.trim();
    if trimmed.is_empty() {
        return Err("file name is empty".to_string());
    }
    if let Some(bad) = trimmed.chars().find(|c| ILLEGAL_NAME_CHARS.contains(c) || c.is_control()) {
        return Err(format!("file name contains an invalid character: {bad:?}"));
    }

    let file_name = if trimmed.to_ascii_lowercase().ends_with(OUTPUT_EXTENSION) {
        trimmed.to_string()
    } else {
        format!("{trimmed}{OUTPUT_EXTENSION}")
    };
    let path = folder.join(&file_name);
    // Claim the path now. `create_new` fails atomically if the name is taken,
    // and the OS reports a real ACL/permission denial here (unlike the readonly
    // bit above). The empty placeholder the sink later overwrites is fine.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(_file) => Ok(path),
        Err(error) => match error.kind() {
            std::io::ErrorKind::AlreadyExists => Err(format!(
                "a file already exists at {} — choose a different name",
                path.display()
            )),
            std::io::ErrorKind::PermissionDenied => Err(format!(
                "destination folder is not writable: {destination_folder}"
            )),
            _ => Err(format!(
                "cannot create the output file at {}: {error}",
                path.display()
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::audio::MinimalDvAudioDecoder;
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::mock_source::MockDvSource;
    use crate::dv::preview::{
        run_preview_stream, PreviewController, PreviewEvent, PreviewTicket, StreamMessage,
    };
    use crate::dv::synth;
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use super::mp4_meta::test_support::{minimal_mp4, SAMPLE_MP4_EPOCH_SECONDS};

    /// What a [`FakeSink`] recorded about a session, shared with the test.
    #[derive(Default)]
    struct SinkLog {
        begins: usize,
        video_writes: usize,
        audio_writes: usize,
        finishes: usize,
        begun_path: Option<PathBuf>,
        video_timestamps: Vec<Duration>,
        audio_timestamps: Vec<Duration>,
        /// Top-left pixel of every video frame actually written, so a test can
        /// tell *which* footage landed in the file (used to prove no tape frame
        /// is skipped across a pause/resume seam).
        video_colors: Vec<[u8; 3]>,
    }

    /// A test double for [`RecordingSink`] that both records its calls *and*
    /// writes real bytes to the path, so the "a file lands at the chosen path"
    /// behaviour is genuinely exercised, not just asserted on a mock counter.
    struct FakeSink {
        log: Arc<Mutex<SinkLog>>,
        fail_on_write: bool,
        /// When set, `begin` writes a minimal but structurally real
        /// `ftyp`+`moov{mvhd, trak{tkhd, mdia{mdhd}}}` stub instead of the
        /// bare `ftyp`-only header — so a test can drive the real recorder
        /// end to end and observe [`super::mp4_meta::patch_recorded_datetime`]
        /// actually rewrite `mvhd`'s creation_time (issue #11). The plain
        /// `ftyp`-only stub (the default) has no `moov` at all, which is
        /// exactly the shape the patcher is required to skip gracefully.
        with_moov: bool,
    }

    impl FakeSink {
        fn new(log: &Arc<Mutex<SinkLog>>) -> Box<FakeSink> {
            Box::new(FakeSink {
                log: Arc::clone(log),
                fail_on_write: false,
                with_moov: false,
            })
        }

        fn failing(log: &Arc<Mutex<SinkLog>>) -> Box<FakeSink> {
            Box::new(FakeSink {
                log: Arc::clone(log),
                fail_on_write: true,
                with_moov: false,
            })
        }

        /// A sink whose finished file carries a real (if minimal) `moov` box
        /// tree, so the issue #11 patch step has something to rewrite.
        fn with_moov(log: &Arc<Mutex<SinkLog>>) -> Box<FakeSink> {
            Box::new(FakeSink {
                log: Arc::clone(log),
                fail_on_write: false,
                with_moov: true,
            })
        }
    }

    /// Reads back `mvhd`'s (version-0) creation_time from a file built by
    /// the shared [`super::mp4_meta::test_support::minimal_mp4`] fixture —
    /// an independent re-parse, not a reuse of `mp4_meta`'s own box walker
    /// (`mp4_meta`'s tests have their own, more thorough independent reader
    /// that also covers `tkhd`/`mdhd` and the 64-bit form). Reading just
    /// `mvhd` is enough here: this suite's job is proving the end-to-end
    /// `Recorder`/`FakeSink` path actually reaches the patch step and writes
    /// real bytes to disk, not re-verifying the box walker itself.
    fn read_mvhd_creation_time(bytes: &[u8]) -> u32 {
        let ftyp_size = u32::from_be_bytes(bytes[0..4].try_into().unwrap()) as usize;
        let moov_payload = ftyp_size + 8;
        let mvhd_payload = moov_payload + 8;
        let creation_time_offset = mvhd_payload + 4;
        u32::from_be_bytes(
            bytes[creation_time_offset..creation_time_offset + 4]
                .try_into()
                .unwrap(),
        )
    }

    impl RecordingSink for FakeSink {
        fn begin(
            &mut self,
            path: &Path,
            _image: &RgbImage,
            _standard: VideoStandard,
        ) -> Result<(), String> {
            // A minimal MP4-shaped header so the written file is a real,
            // non-empty artifact at the chosen path.
            let bytes = if self.with_moov {
                minimal_mp4(false, 0)
            } else {
                b"\0\0\0\x18ftypmp42".to_vec()
            };
            std::fs::write(path, &bytes).map_err(|e| e.to_string())?;
            let mut log = self.log.lock().unwrap();
            log.begins += 1;
            log.begun_path = Some(path.to_path_buf());
            Ok(())
        }

        fn write_video(&mut self, image: &RgbImage, timestamp: Duration) -> Result<(), String> {
            if self.fail_on_write {
                return Err("simulated encoder failure".to_string());
            }
            let mut log = self.log.lock().unwrap();
            log.video_writes += 1;
            log.video_timestamps.push(timestamp);
            log.video_colors
                .push([image.pixels[0], image.pixels[1], image.pixels[2]]);
            Ok(())
        }

        fn write_audio(&mut self, _audio: &AudioFrame, timestamp: Duration) -> Result<(), String> {
            let mut log = self.log.lock().unwrap();
            log.audio_writes += 1;
            log.audio_timestamps.push(timestamp);
            Ok(())
        }

        fn finish(&mut self) -> Result<(), String> {
            self.log.lock().unwrap().finishes += 1;
            Ok(())
        }
    }

    /// A controller over a *looping* mock source, so a test can pace or record
    /// more frames than a short clip holds — the recording tests care about a
    /// continuous stream, not about the deck reaching the end of the tape (that
    /// is [`controller_over_stopping`]'s and the end-of-tape tests' concern).
    fn controller_over(clip: Vec<u8>) -> PreviewController {
        let controller =
            PreviewController::new(Box::new(MinimalDvDecoder), Box::new(MinimalDvAudioDecoder));
        controller.set_source(Box::new(MockDvSource::looping(clip)));
        controller
    }

    /// A controller over a default (stop-at-end) mock source, for the
    /// end-of-tape tests (issue #36) where the deck must run off the end of the
    /// tape and stop itself.
    fn controller_over_stopping(clip: Vec<u8>) -> PreviewController {
        let controller =
            PreviewController::new(Box::new(MinimalDvDecoder), Box::new(MinimalDvAudioDecoder));
        controller.set_source(Box::new(MockDvSource::from_bytes(clip)));
        controller
    }

    /// Collects the status events an attached recorder emits.
    fn collector() -> (Arc<Mutex<Vec<RecordingStatusEvent>>>, RecordingStatusEmit) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let emit: RecordingStatusEmit =
            Box::new(move |event| sink.lock().unwrap().push(event));
        (events, emit)
    }

    /// Drives the paced stream loop against a fake clock, stopping the preview
    /// after `max_frames` frames — the same shape the preview tests use, so the
    /// tee runs through the exact production loop.
    fn run_frames(controller: &PreviewController, ticket: &PreviewTicket, max_frames: usize) {
        let clock = Cell::new(Instant::now());
        let frames = Cell::new(0usize);
        run_preview_stream(
            controller,
            ticket,
            |message| {
                if matches!(message, StreamMessage::Frame(_)) {
                    frames.set(frames.get() + 1);
                    if frames.get() >= max_frames {
                        controller.stop();
                    }
                }
                Ok(())
            },
            |delay| clock.set(clock.get() + delay),
            || clock.get(),
        );
    }

    #[test]
    fn records_a_full_session_and_writes_the_file_to_the_chosen_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[10, 20, 30]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();

        controller
            .attach_recording(FakeSink::new(&log), path.clone(), emit)
            .expect("recording attaches to the running preview");
        run_frames(&controller, &ticket, 3);

        let log = log.lock().unwrap();
        assert_eq!(log.begins, 1, "the sink is opened exactly once");
        assert_eq!(log.video_writes, 3, "every frame's video is written");
        assert_eq!(log.audio_writes, 3, "every frame's audio is written alongside");
        assert_eq!(log.finishes, 1, "the sink is finalized exactly once");
        assert_eq!(log.begun_path.as_deref(), Some(path.as_path()));
        assert!(path.exists(), "a real file lands at the chosen path");
        assert!(!std::fs::read(&path).unwrap().is_empty(), "the file is non-empty");

        assert_eq!(
            *events.lock().unwrap(),
            vec![
                RecordingStatusEvent::Recording {
                    path: path.display().to_string()
                },
                RecordingStatusEvent::Stopped {
                    path: path.display().to_string(),
                    reason: StopReason::Manual,
                },
            ],
        );
    }

    #[test]
    fn records_a_full_session_embeds_the_cassette_datetime_into_the_mp4() {
        // Issue #11's headline acceptance criterion, end to end through the
        // mock: a frame carrying the fixture's REC DATE/REC TIME packs is
        // decoded, teed into the recorder, and — once the sink finalizes —
        // the recorded datetime is patched into the finished file's `mvhd`.
        // `FakeSink::with_moov` stands in for the real Media Foundation
        // sink's finished file; the patch step that runs against it in
        // `Recorder::finish` is the exact same code path production uses.
        let clip = synth::encode_frame_with_datetime(
            VideoStandard::Pal,
            [10, 20, 30],
            synth::SynthTone::SILENT,
            synth::FIXTURE_RECORDED_DATETIME,
        )
        .as_bytes()
        .to_vec();
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(clip);
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::with_moov(&log), path.clone(), emit)
            .expect("recording attaches");

        run_frames(&controller, &ticket, 1);

        let bytes = std::fs::read(&path).expect("finished file exists");
        // 2003-07-14 21:30:00 UTC in MP4/QuickTime epoch seconds — see
        // `test_support::SAMPLE_MP4_EPOCH_SECONDS` for the hand-derived
        // computation this matches (`FIXTURE_RECORDED_DATETIME` is the same
        // datetime).
        assert_eq!(
            read_mvhd_creation_time(&bytes),
            SAMPLE_MP4_EPOCH_SECONDS as u32,
            "the finished file's mvhd creation_time is the cassette's recorded date/time",
        );
    }

    #[test]
    fn the_embedded_datetime_is_the_first_written_frames_not_the_last() {
        // A tape's REC DATE/REC TIME packs advance with the footage. The file
        // must carry the datetime where the captured footage *starts* (the
        // dvgrab/WinDV convention), not drift to the last frame's — an
        // hour-long capture would otherwise be stamped an hour late.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        let mut recorder = Recorder::new(FakeSink::with_moov(&log), path.clone(), emit, None);
        let image = RgbImage::solid(720, 576, [1, 2, 3]);
        let audio = AudioFrame::silent(VideoStandard::Pal.audio_samples_per_frame());
        let first = RecordedDatetime {
            year: 2003,
            month: 7,
            day: 14,
            hour: 21,
            minute: 30,
            second: 0,
        };
        let later = RecordedDatetime { hour: 22, ..first };

        assert!(recorder.write(&image, &audio, VideoStandard::Pal, Some(first)).is_continue());
        assert!(recorder.write(&image, &audio, VideoStandard::Pal, Some(later)).is_continue());
        recorder.finish(StopReason::Manual).expect("finalizes");

        let bytes = std::fs::read(&path).expect("finished file exists");
        assert_eq!(
            read_mvhd_creation_time(&bytes),
            SAMPLE_MP4_EPOCH_SECONDS as u32, // `first`, 21:30 — not `later`, 22:30
            "the file is stamped with the footage's starting datetime",
        );
    }

    #[test]
    fn a_datetime_seen_only_while_paused_is_not_embedded() {
        // Pause skips the footage entirely — a datetime carried by frames the
        // file does not contain must not label the file.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        let mut recorder = Recorder::new(FakeSink::with_moov(&log), path.clone(), emit, None);
        let image = RgbImage::solid(720, 576, [1, 2, 3]);
        let audio = AudioFrame::silent(VideoStandard::Pal.audio_samples_per_frame());
        let paused_only = RecordedDatetime {
            year: 2005,
            month: 1,
            day: 1,
            hour: 12,
            minute: 0,
            second: 0,
        };

        assert!(recorder.write(&image, &audio, VideoStandard::Pal, None).is_continue()); // opens the sink
        recorder.set_paused(true);
        assert!(recorder.write(&image, &audio, VideoStandard::Pal, Some(paused_only)).is_continue());
        recorder.set_paused(false);
        assert!(recorder.write(&image, &audio, VideoStandard::Pal, None).is_continue());
        recorder.finish(StopReason::Manual).expect("finalizes");

        let bytes = std::fs::read(&path).expect("finished file exists");
        assert_eq!(
            read_mvhd_creation_time(&bytes),
            0, // the with_moov stub's placeholder — no patch may have run
            "footage skipped by pause must not supply the file's datetime",
        );
    }

    #[test]
    fn a_datetime_first_detected_mid_recording_is_still_embedded() {
        // The tape's packs are not guaranteed on the very first frame (e.g.
        // recording starts during a dropout): a datetime latched later in the
        // session must still land in the finished file.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        let mut recorder = Recorder::new(FakeSink::with_moov(&log), path.clone(), emit, None);
        let image = RgbImage::solid(720, 576, [1, 2, 3]);
        let audio = AudioFrame::silent(VideoStandard::Pal.audio_samples_per_frame());
        let detected = RecordedDatetime {
            year: 2003,
            month: 7,
            day: 14,
            hour: 21,
            minute: 30,
            second: 0,
        };

        assert!(recorder.write(&image, &audio, VideoStandard::Pal, None).is_continue());
        assert!(recorder.write(&image, &audio, VideoStandard::Pal, Some(detected)).is_continue());
        recorder.finish(StopReason::Manual).expect("finalizes");

        let bytes = std::fs::read(&path).expect("finished file exists");
        assert_eq!(read_mvhd_creation_time(&bytes), SAMPLE_MP4_EPOCH_SECONDS as u32);
    }

    #[test]
    fn stream_teardown_while_recording_finalizes_and_reports_stopped() {
        // The preview is stopped by the loop itself (max_frames) rather than by
        // an explicit stop_recording: teardown must still close the file.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path.clone(), emit)
            .expect("recording attaches");

        run_frames(&controller, &ticket, 2);

        assert_eq!(log.lock().unwrap().finishes, 1, "teardown finalizes the sink");
        assert!(
            matches!(
                events.lock().unwrap().last(),
                Some(RecordingStatusEvent::Stopped { .. })
            ),
            "teardown reports a clean stop, not silent loss",
        );
    }

    #[test]
    fn signal_loss_frames_are_not_recorded() {
        // A clip of frame, dropout, dropout, frame: the dropouts are signal
        // loss and must not be written to the file.
        let mut clip = synth::encode_frame(VideoStandard::Pal, [1, 1, 1])
            .as_bytes()
            .to_vec();
        clip.extend_from_slice(synth::encode_dropout(VideoStandard::Pal).as_bytes());
        clip.extend_from_slice(synth::encode_dropout(VideoStandard::Pal).as_bytes());
        clip.extend_from_slice(synth::encode_frame(VideoStandard::Pal, [2, 2, 2]).as_bytes());
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(clip);
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        run_frames(&controller, &ticket, 2);

        let log = log.lock().unwrap();
        assert_eq!(
            log.video_writes, 2,
            "only the two real frames are recorded; the dropouts are skipped",
        );
        assert_eq!(log.begins, 1, "a dropout does not error the recording");
    }

    #[test]
    fn a_sink_write_failure_reports_error_finalizes_and_detaches() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[9, 9, 9]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::failing(&log), path, emit)
            .expect("recording attaches");

        // Runs without panicking; the failed write detaches the recorder.
        run_frames(&controller, &ticket, 2);

        assert!(log.lock().unwrap().finishes >= 1, "a failed write still finalizes best-effort");
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, RecordingStatusEvent::Error { .. })),
            "a mid-recording write failure surfaces as an error status",
        );
        assert_eq!(
            controller.recording_snapshot().state,
            RecordingLifecycle::Idle,
            "a failed recording detaches, so the pipeline is idle again",
        );
    }

    #[test]
    fn recording_requires_the_preview_stream_to_be_running() {
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let (_events, emit) = collector();
        let log = Arc::new(Mutex::new(SinkLog::default()));

        let error = controller
            .attach_recording(FakeSink::new(&log), PathBuf::from("/tmp/x.mp4"), emit)
            .expect_err("recording without a running preview must be refused");

        assert!(error.contains("Start the preview"), "got: {error}");
    }

    #[test]
    fn starting_a_second_recording_while_one_runs_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let _ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("first recording attaches");

        let (_events2, emit2) = collector();
        let second = resolve_output_path(dir.path().to_str().unwrap(), "clip2").expect("valid");
        let error = controller
            .attach_recording(FakeSink::new(&log), second, emit2)
            .expect_err("a second concurrent recording must be refused");

        assert!(error.contains("already in progress"), "got: {error}");
    }

    #[test]
    fn stopping_when_idle_is_a_clear_error() {
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));

        let error = controller
            .stop_recording()
            .expect_err("stopping with nothing recording must error");

        assert!(error.contains("no recording"), "got: {error}");
    }

    #[test]
    fn a_paused_recorder_write_is_a_no_op_that_never_touches_the_sink() {
        // Lower-level than the controller integration test: exercises
        // `Recorder::write`'s early return directly, via `set_paused`/
        // `is_paused` rather than the controller's `pause`/`resume` (which
        // additionally emit status). Confirms the sink isn't even *opened*
        // while paused — a paused write does nothing at all, not just skip
        // the frame counters.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        let mut recorder = Recorder::new(FakeSink::new(&log), path, emit, None);

        assert!(!recorder.is_paused(), "a fresh recorder starts unpaused");
        recorder.set_paused(true);
        assert!(recorder.is_paused());

        let image = RgbImage::solid(720, 576, [1, 2, 3]);
        let audio = AudioFrame::silent(VideoStandard::Pal.audio_samples_per_frame());
        let outcome = recorder.write(&image, &audio, VideoStandard::Pal, None);

        assert_eq!(outcome, ControlFlow::Continue(()), "a paused write is not an error");
        let log = log.lock().unwrap();
        assert_eq!(log.begins, 0, "a paused recorder never even opens the sink");
        assert_eq!(log.video_writes, 0);
        assert_eq!(log.audio_writes, 0);
    }

    #[test]
    fn pause_skips_writes_and_resume_continues_the_grid_with_no_gap() {
        // The headline acceptance test (issue #9): pause is a count-based
        // skip, not a wall-clock gap. Frames pumped while paused must not
        // reach the sink or advance either counter, so the frames recorded
        // before and after the pause land on one contiguous grid —
        // n × frame_interval, with no jump at the seam.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path.clone(), emit)
            .expect("recording attaches");

        // Two frames recorded before the pause.
        controller.next_event(&ticket);
        controller.next_event(&ticket);

        controller.pause_recording().expect("pauses a running recording");
        assert_eq!(
            controller.recording_snapshot().state,
            RecordingLifecycle::Paused,
            "the snapshot reflects the pause",
        );

        // Three frames pumped while paused: must not be written.
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        assert_eq!(
            log.lock().unwrap().video_writes,
            2,
            "frames pumped while paused must not reach the sink",
        );
        assert_eq!(
            log.lock().unwrap().audio_writes,
            2,
            "audio, too, is skipped while paused",
        );

        controller.resume_recording().expect("resumes a paused recording");
        assert_eq!(
            controller.recording_snapshot().state,
            RecordingLifecycle::Recording,
            "the snapshot reports recording again after resume",
        );

        // Two more frames recorded after resume.
        controller.next_event(&ticket);
        controller.next_event(&ticket);

        controller.stop_recording().expect("stops cleanly");

        let log = log.lock().unwrap();
        assert_eq!(
            log.video_writes, 4,
            "only the four frames outside the pause are written",
        );
        let interval = VideoStandard::Pal.frame_interval();
        let expected: Vec<Duration> = (0..4u32).map(|n| interval * n).collect();
        assert_eq!(
            log.video_timestamps, expected,
            "timestamps are exactly n × frame_interval — contiguous, no jump across the pause",
        );

        assert_eq!(
            *events.lock().unwrap(),
            vec![
                RecordingStatusEvent::Recording {
                    path: path.display().to_string()
                },
                RecordingStatusEvent::Paused {
                    path: path.display().to_string()
                },
                RecordingStatusEvent::Recording {
                    path: path.display().to_string()
                },
                RecordingStatusEvent::Stopped {
                    path: path.display().to_string(),
                    reason: StopReason::Manual,
                },
            ],
            "paused emits once, resume re-emits recording (no distinct 'resumed' event)",
        );
    }

    #[test]
    fn stream_teardown_while_paused_still_finalizes_a_valid_file() {
        // Pausing must not change how teardown behaves: `stop` (and the other
        // deterministic teardowns) call `finish` regardless of the paused
        // flag, so a recording paused when the preview stops still closes a
        // valid file.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        controller.next_event(&ticket);
        controller.pause_recording().expect("pauses");

        controller.stop();

        assert_eq!(
            log.lock().unwrap().finishes,
            1,
            "teardown finalizes even while paused",
        );
        assert!(
            matches!(
                events.lock().unwrap().last(),
                Some(RecordingStatusEvent::Stopped { .. })
            ),
            "a paused recording still tears down to a clean stop, not silent loss",
        );
    }

    #[test]
    fn pausing_the_recording_freezes_the_tape_and_resume_skips_no_footage() {
        // Issue #9 follow-up: pausing the recording must also freeze the tape
        // deck, so footage does not roll past unrecorded. Uses a clip of five
        // distinct frames so the *content* recorded across the pause is
        // observable: if the deck kept rolling while paused, the read head
        // would advance past frames 2–3 and resume would record later footage
        // (here it would loop back to frames 0–1). Freezing the deck holds the
        // position, so the four recorded frames are the four consecutive tape
        // frames with nothing skipped.
        use crate::dv::TransportState;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(
            VideoStandard::Pal,
            &[[20, 20, 20], [70, 70, 70], [120, 120, 120], [170, 170, 170], [220, 220, 220]],
        ));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        // A running recording plays the tape.
        assert_eq!(controller.transport_state(), Some(TransportState::Playing));

        // Record the first two frames.
        controller.next_event(&ticket);
        controller.next_event(&ticket);

        controller.pause_recording().expect("pauses a running recording");
        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Paused),
            "pausing the recording freezes the tape deck",
        );

        // Frames pumped while paused: the deck is frozen (re-showing the same
        // still) and the recorder skips them, so the read head does not advance.
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        controller.next_event(&ticket);

        controller.resume_recording().expect("resumes a paused recording");
        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Playing),
            "resuming the recording rolls the tape again",
        );

        // Record two more frames, then stop.
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        controller.stop_recording().expect("stops cleanly");

        let log = log.lock().unwrap();
        assert_eq!(log.video_colors.len(), 4, "only the four unpaused frames are recorded");
        // The frames after the pause are the tape's *next* footage, not a
        // rewound/looped repeat — had the deck rolled on while paused, frames
        // 2 and 3 here would equal frames 0 and 1 (the clip looping back).
        assert_ne!(
            log.video_colors[2], log.video_colors[0],
            "the frame after resume is fresh footage, not skipped-past-and-looped",
        );
        assert_ne!(log.video_colors[3], log.video_colors[1]);
        let distinct: std::collections::HashSet<_> = log.video_colors.iter().collect();
        assert_eq!(
            distinct.len(),
            4,
            "all four recorded frames are consecutive, distinct tape footage: {:?}",
            log.video_colors,
        );
    }

    #[test]
    fn starting_a_recording_plays_a_stopped_tape() {
        // Issue #33: recording a tape is a single action — Start recording
        // rolls the deck itself, instead of recording dead air from a stopped
        // tape until the user notices they also had to press Play.
        use crate::dv::{TransportCommand, TransportState};
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[10, 20, 30]]));
        controller.transport(TransportCommand::Stop);
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();

        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Playing),
            "starting a recording must roll the tape itself",
        );
        // The rolling tape immediately feeds the recording: the next poll
        // yields real footage into the file, not a stopped deck's NoSignal.
        assert!(matches!(
            controller.next_event(&ticket),
            PreviewEvent::Frame { .. }
        ));
        assert_eq!(log.lock().unwrap().video_writes, 1);
    }

    #[test]
    fn stopping_a_recording_stops_the_tape_even_when_playback_was_started_manually() {
        // Issue #33's stop-scope decision: Stop recording *always* halts the
        // deck — one predictable rule, no hidden state about who started the
        // tape. The mock deck starts out Playing, standing in for the user
        // having pressed Play manually before recording.
        use crate::dv::TransportState;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[10, 20, 30]]));
        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Playing),
            "precondition: the tape is already rolling before the recording starts",
        );
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");
        controller.next_event(&ticket);

        controller.stop_recording().expect("stops cleanly");

        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Stopped),
            "stopping the recording must stop the tape, not leave it rolling",
        );
        assert_eq!(log.lock().unwrap().finishes, 1, "the file still finalizes");
    }

    #[test]
    fn stopping_when_idle_leaves_the_tape_transport_alone() {
        // The coupling fires only when a recording actually ends: a rejected
        // stop (nothing recording) must not halt a tape the user is playing
        // for preview.
        use crate::dv::TransportState;
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        assert_eq!(controller.transport_state(), Some(TransportState::Playing));

        controller
            .stop_recording()
            .expect_err("stopping with nothing recording must error");

        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Playing),
            "a rejected stop must not touch the transport",
        );
    }

    /// A source that emits frames but ignores transport commands entirely —
    /// it keeps the [`DvSource`] trait's default no-op `transport` and
    /// `Stopped`-pinned `transport_state`, the shape of the real Firewire
    /// source today (#32).
    struct DeafTransportSource(MockDvSource);

    impl crate::dv::DvSource for DeafTransportSource {
        fn next_signal(&mut self) -> crate::dv::DvSignal {
            self.0.next_signal()
        }
    }

    #[test]
    fn recording_still_works_on_a_source_that_ignores_transport_commands() {
        // Issue #33: the transport coupling fires on every recording, but a
        // source that drops the commands (the real Firewire adapter, #32)
        // must record exactly as before — the coupling is best-effort, never
        // a gate.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller =
            PreviewController::new(Box::new(MinimalDvDecoder), Box::new(MinimalDvAudioDecoder));
        controller.set_source(Box::new(DeafTransportSource(MockDvSource::from_bytes(
            synth::clip(VideoStandard::Pal, &[[10, 20, 30], [40, 50, 60]]),
        ))));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();

        controller
            .attach_recording(FakeSink::new(&log), path.clone(), emit)
            .expect("recording attaches even though the Play command is dropped");
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        controller
            .stop_recording()
            .expect("stops cleanly even though the Stop command is dropped");

        let log = log.lock().unwrap();
        assert_eq!(log.video_writes, 2, "frames still land in the file");
        assert_eq!(log.finishes, 1, "the file still finalizes");
        assert!(path.exists(), "a real file lands at the chosen path");
        assert!(
            matches!(
                events.lock().unwrap().last(),
                Some(RecordingStatusEvent::Stopped { .. })
            ),
            "the recording lifecycle completes despite the deaf transport",
        );
    }

    #[test]
    fn pausing_when_idle_is_a_clear_error() {
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));

        let error = controller
            .pause_recording()
            .expect_err("pausing with nothing recording must error");

        assert!(error.contains("no recording"), "got: {error}");
    }

    #[test]
    fn resuming_when_idle_is_a_clear_error() {
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));

        let error = controller
            .resume_recording()
            .expect_err("resuming with nothing recording must error");

        assert!(error.contains("no recording"), "got: {error}");
    }

    #[test]
    fn resuming_a_recording_that_is_not_paused_is_a_clear_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let _ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        let error = controller
            .resume_recording()
            .expect_err("resuming a recording that isn't paused must error");

        assert!(error.contains("not paused"), "got: {error}");
    }

    #[test]
    fn pausing_an_already_paused_recording_is_a_clear_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let _ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");
        controller.pause_recording().expect("first pause succeeds");

        let error = controller
            .pause_recording()
            .expect_err("pausing an already-paused recording must error");

        assert!(error.contains("already paused"), "got: {error}");
    }

    #[test]
    fn recorded_duration_is_zero_before_any_frame_is_written() {
        // Issue #10: no frame has landed yet (pinned is None), so the counter
        // must read zero rather than panicking or reading a stale index.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        let recorder = Recorder::new(FakeSink::new(&log), path, emit, None);

        assert_eq!(recorder.recorded_duration(), Duration::ZERO);
    }

    #[test]
    fn recorded_duration_advances_by_frame_interval_per_written_frame() {
        // Issue #10: the duration is video_frame_index × the pinned standard's
        // frame_interval — the same grid the video timestamps ride. Drives
        // frames one at a time (rather than `run_frames`, which stops — and so
        // finalizes/detaches — the recording) so the snapshot is read while
        // still recording.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        let interval = VideoStandard::Pal.frame_interval();
        for n in 1..=4u32 {
            controller.next_event(&ticket);
            assert_eq!(
                controller.recording_snapshot().recorded_ms,
                (interval * n).as_millis() as u64,
                "after {n} written frames the duration is {n} × frame_interval",
            );
        }
    }

    #[test]
    fn recorded_duration_does_not_advance_while_paused_and_resumes_after() {
        // Issue #10: because the duration is derived from video_frame_index,
        // and pause/resume is count-based (issue #9), the duration must freeze
        // across a pause and resume advancing afterwards with no jump.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        // Two frames recorded before the pause.
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        let interval = VideoStandard::Pal.frame_interval();
        let before_pause = controller.recording_snapshot().recorded_ms;
        assert_eq!(before_pause, (interval * 2).as_millis() as u64);

        controller.pause_recording().expect("pauses a running recording");

        // Frames pumped while paused must not advance the duration.
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        assert_eq!(
            controller.recording_snapshot().recorded_ms,
            before_pause,
            "the duration is frozen while paused",
        );

        controller.resume_recording().expect("resumes a paused recording");

        // Two more frames recorded after resume.
        controller.next_event(&ticket);
        controller.next_event(&ticket);

        assert_eq!(
            controller.recording_snapshot().recorded_ms,
            (interval * 4).as_millis() as u64,
            "the duration resumes advancing after resume, with no jump across the pause",
        );
    }

    #[test]
    fn recording_snapshot_carries_recorded_duration_in_milliseconds() {
        // Issue #10: the idle snapshot reports a zero duration, and once
        // recording, recordedMs reflects the recorder's recorded_duration().
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        assert_eq!(
            controller.recording_snapshot().recorded_ms,
            0,
            "an idle snapshot reports zero recorded duration",
        );

        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        // Driven one frame at a time (not `run_frames`, which stops — and so
        // finalizes/detaches — the recording) so the snapshot is read while
        // still recording.
        controller.next_event(&ticket);
        controller.next_event(&ticket);
        controller.next_event(&ticket);

        let interval = VideoStandard::Pal.frame_interval();
        assert_eq!(
            controller.recording_snapshot().recorded_ms,
            (interval * 3).as_millis() as u64,
        );
    }

    #[test]
    fn missing_destination_folder_is_rejected() {
        let error = resolve_output_path("/no/such/folder/here", "clip").unwrap_err();
        assert!(error.contains("does not exist"), "got: {error}");
    }

    #[test]
    fn a_file_as_destination_is_rejected() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("not-a-folder");
        std::fs::write(&file, b"x").unwrap();

        let error = resolve_output_path(file.to_str().unwrap(), "clip").unwrap_err();

        assert!(error.contains("not a folder"), "got: {error}");
    }

    #[test]
    fn an_empty_file_name_is_rejected() {
        let dir = tempfile::tempdir().expect("temp dir");
        let error = resolve_output_path(dir.path().to_str().unwrap(), "   ").unwrap_err();
        assert!(error.contains("empty"), "got: {error}");
    }

    #[test]
    fn a_file_name_with_a_path_separator_is_rejected() {
        let dir = tempfile::tempdir().expect("temp dir");
        for name in ["sub/clip", "sub\\clip"] {
            let error = resolve_output_path(dir.path().to_str().unwrap(), name).unwrap_err();
            assert!(error.contains("invalid character"), "{name}: {error}");
        }
    }

    #[test]
    fn a_file_name_with_an_illegal_character_is_rejected() {
        let dir = tempfile::tempdir().expect("temp dir");
        let error = resolve_output_path(dir.path().to_str().unwrap(), "clip?").unwrap_err();
        assert!(error.contains("invalid character"), "got: {error}");
    }

    #[test]
    fn the_mp4_extension_is_appended_but_never_doubled() {
        // Each resolve claims its output, so give each a fresh folder rather
        // than colliding on the same claimed name.
        let plain_dir = tempfile::tempdir().expect("temp dir");
        let plain = resolve_output_path(plain_dir.path().to_str().unwrap(), "holiday").unwrap();
        assert_eq!(plain.file_name().unwrap(), "holiday.mp4");

        let typed_dir = tempfile::tempdir().expect("temp dir");
        let typed = resolve_output_path(typed_dir.path().to_str().unwrap(), "holiday.mp4").unwrap();
        assert_eq!(
            typed.file_name().unwrap(),
            "holiday.mp4",
            "a name that already ends in .mp4 must not become .mp4.mp4",
        );

        let upper_dir = tempfile::tempdir().expect("temp dir");
        let upper = resolve_output_path(upper_dir.path().to_str().unwrap(), "holiday.MP4").unwrap();
        assert_eq!(
            upper.file_name().unwrap(),
            "holiday.MP4",
            "the extension check is case-insensitive",
        );
    }

    #[test]
    fn an_existing_target_file_is_rejected_and_left_untouched() {
        let dir = tempfile::tempdir().expect("temp dir");
        let existing = dir.path().join("clip.mp4");
        std::fs::write(&existing, b"original contents").unwrap();

        let error = resolve_output_path(dir.path().to_str().unwrap(), "clip").unwrap_err();

        assert!(error.contains("already exists"), "got: {error}");
        assert_eq!(
            std::fs::read(&existing).unwrap(),
            b"original contents",
            "refusing a duplicate must not touch the existing file",
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_destination_folder_is_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("temp dir");
        let mut perms = std::fs::metadata(dir.path()).unwrap().permissions();
        perms.set_mode(0o555);
        std::fs::set_permissions(dir.path(), perms).unwrap();

        let error = resolve_output_path(dir.path().to_str().unwrap(), "clip").unwrap_err();

        // Restore write permission so the temp dir can be cleaned up.
        let mut perms = std::fs::metadata(dir.path()).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(dir.path(), perms).unwrap();

        assert!(error.contains("not writable"), "got: {error}");
    }

    #[test]
    fn stopping_before_any_frame_removes_the_placeholder_and_errors() {
        // The output is claimed at start, so a placeholder exists before the
        // first frame. Stopping with zero frames captured must not report a
        // phantom "Saved as" for that empty placeholder (F3).
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        assert!(path.exists(), "the output is claimed eagerly at start");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let _ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path.clone(), emit)
            .expect("recording attaches");

        // No frames were ever pumped, so the sink never opened.
        let error = controller
            .stop_recording()
            .expect_err("stopping before any frame is an error, not a save");

        assert!(error.contains("before any frames"), "got: {error}");
        assert!(
            !path.exists(),
            "the claimed placeholder is removed, not left as a phantom save",
        );
        assert_eq!(log.lock().unwrap().begins, 0, "the sink never opened");
        assert!(
            matches!(
                events.lock().unwrap().last(),
                Some(RecordingStatusEvent::Error { .. })
            ),
            "a zero-frame stop reports error, not stopped",
        );
    }

    #[test]
    fn ntsc_audio_timestamps_advance_by_each_buffers_pcm_duration() {
        // Each NTSC audio buffer carries a constant 1602 samples (33.375 ms),
        // which does *not* equal the 33.3667 ms frame interval. Audio time must
        // follow the PCM actually written, not the video frame index (F5).
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Ntsc, &[[10, 20, 30]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        run_frames(&controller, &ticket, 5);

        let log = log.lock().unwrap();
        let buffer = Duration::from_nanos(
            VideoStandard::Ntsc.audio_samples_per_frame() as u64 * 1_000_000_000 / 48_000,
        );
        assert_eq!(buffer, Duration::from_nanos(33_375_000));
        assert_ne!(
            buffer,
            VideoStandard::Ntsc.frame_interval(),
            "the whole point: the audio buffer duration is not the frame interval",
        );
        assert!(log.audio_timestamps.len() >= 2);
        assert_eq!(log.audio_timestamps[0], Duration::ZERO);
        for pair in log.audio_timestamps.windows(2) {
            assert_eq!(
                pair[1] - pair[0],
                buffer,
                "each NTSC audio buffer advances by its own PCM duration",
            );
        }
    }

    #[test]
    fn video_timestamps_follow_the_pinned_frame_grid() {
        // Video time is frame index × the *pinned* standard's interval, fixed at
        // begin, so a later frame can never retroactively rescale past times (F6).
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        run_frames(&controller, &ticket, 4);

        let log = log.lock().unwrap();
        assert_eq!(log.video_timestamps.len(), 4);
        for (n, at) in log.video_timestamps.iter().enumerate() {
            assert_eq!(
                *at,
                VideoStandard::Pal.frame_interval() * n as u32,
                "video frame {n} sits on the pinned PAL grid",
            );
        }
    }

    #[test]
    fn switching_the_source_finalizes_the_attached_recording() {
        // A mid-recording source change ends the recording cleanly (stopped
        // event, complete file) rather than feeding the pinned encoder a
        // possibly-different standard/geometry (F6).
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        // Record one frame, then swap the source.
        assert!(matches!(
            controller.next_event(&ticket),
            PreviewEvent::Frame { .. }
        ));
        assert_eq!(
            controller.recording_snapshot().state,
            RecordingLifecycle::Recording,
        );
        controller.set_source(Box::new(MockDvSource::from_bytes(synth::clip(
            VideoStandard::Ntsc,
            &[[9, 9, 9]],
        ))));

        assert_eq!(
            controller.recording_snapshot().state,
            RecordingLifecycle::Idle,
            "a source change finalizes and detaches the recording",
        );
        assert_eq!(log.lock().unwrap().finishes, 1, "the file is closed cleanly");
        assert!(
            matches!(
                events.lock().unwrap().last(),
                Some(RecordingStatusEvent::Stopped { .. })
            ),
            "a source change reports a clean stop",
        );
    }

    #[test]
    fn a_mid_recording_standard_change_ends_the_recording_on_the_error_path() {
        // A source that yields a PAL frame then an NTSC one (geometry changing
        // under a still-attached recorder). The recorder pins PAL at begin and
        // takes the error path on the mismatch rather than writing (F6). Raw
        // synthetic frames of each standard exercise the same decoded-geometry
        // pinning `VideoStandard::of_image` drives (see `preview.rs`).
        struct ShiftingSource {
            frames: Vec<crate::dv::DvFrame>,
            index: usize,
        }
        impl crate::dv::DvSource for ShiftingSource {
            fn next_signal(&mut self) -> crate::dv::DvSignal {
                let i = self.index.min(self.frames.len() - 1);
                self.index += 1;
                crate::dv::DvSignal::Frame(self.frames[i].clone())
            }
        }
        let pal = synth::encode_frame(VideoStandard::Pal, [1, 2, 3]);
        let ntsc = synth::encode_frame(VideoStandard::Ntsc, [4, 5, 6]);

        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller =
            PreviewController::new(Box::new(MinimalDvDecoder), Box::new(MinimalDvAudioDecoder));
        controller.set_source(Box::new(ShiftingSource {
            frames: vec![pal, ntsc],
            index: 0,
        }));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        // First (PAL) frame is recorded; the second (NTSC) mismatches.
        controller.next_event(&ticket);
        controller.next_event(&ticket);

        let log = log.lock().unwrap();
        assert_eq!(log.begins, 1, "the sink opens once, at the pinned PAL frame");
        assert_eq!(
            log.video_writes, 1,
            "only the pinned-standard frame is written; the mismatch is not",
        );
        assert_eq!(log.finishes, 1, "the mismatched recording is finalized");
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, RecordingStatusEvent::Error { .. })),
            "a mid-recording standard change surfaces as an error",
        );
        assert_eq!(
            controller.recording_snapshot().state,
            RecordingLifecycle::Idle,
            "the mismatched recording detaches",
        );
    }

    #[test]
    fn a_stale_loops_teardown_does_not_finalize_the_successors_recording() {
        // The race: a stale detached streaming loop (its preview stopped and
        // restarted) must not finalize a recording attached under the *new*
        // generation. `finalize_recording` is generation-scoped, so the stale
        // ticket's teardown is a no-op (F1).
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let stale = controller.begin().expect("first begin");
        controller.stop();
        let _fresh = controller.begin().expect("restart after stop");

        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("the successor's recording attaches under the new generation");

        // The stale loop reaches its teardown and tries to finalize.
        controller.finalize_recording(&stale);

        assert_eq!(
            controller.recording_snapshot().state,
            RecordingLifecycle::Recording,
            "the successor's recording must survive a stale loop's teardown",
        );
        assert_eq!(
            log.lock().unwrap().finishes,
            0,
            "a stale loop must not finalize the new generation's recording",
        );
    }

    // --- End-of-tape auto-stop (issue #36) -------------------------------

    /// A PAL clip of `frames` distinct-ish frames, long enough that playback
    /// lasts well over the transport poll interval so the end-of-tape watcher
    /// observes the deck *running* (and arms) before the tape ends.
    fn long_pal_clip(frames: usize) -> Vec<u8> {
        let colors: Vec<[u8; 3]> = (0..frames)
            .map(|n| {
                let v = (10 + (n % 200)) as u8;
                [v, v, v]
            })
            .collect();
        synth::clip(VideoStandard::Pal, &colors)
    }

    /// Drives the paced stream loop against a fake clock until the recording
    /// produces a terminal event (`stopped`/`error`) or `max_sim` of simulated
    /// time elapses — then stops the preview. Unlike [`run_frames`] it does not
    /// cut off after N frames: the point is to let the end-of-tape transport
    /// watcher (issue #36) run across simulated seconds. `on_frame(n, ctrl)` is
    /// invoked as each frame is emitted, so a test can inject a transport
    /// command mid-stream (a user Stop, a fast-forward, a pause).
    fn run_until_recording_ends(
        controller: &PreviewController,
        ticket: &PreviewTicket,
        events: &Arc<Mutex<Vec<RecordingStatusEvent>>>,
        max_sim: Duration,
        on_frame: impl Fn(usize, &PreviewController),
    ) {
        let start = Instant::now();
        let clock = Cell::new(start);
        let frames = Cell::new(0usize);
        run_preview_stream(
            controller,
            ticket,
            |message| {
                if matches!(message, StreamMessage::Frame(_)) {
                    frames.set(frames.get() + 1);
                    on_frame(frames.get(), controller);
                }
                let ended = events.lock().unwrap().iter().any(|event| {
                    matches!(
                        event,
                        RecordingStatusEvent::Stopped { .. } | RecordingStatusEvent::Error { .. }
                    )
                });
                if ended || clock.get().duration_since(start) >= max_sim {
                    controller.stop();
                }
                Ok(())
            },
            |delay| clock.set(clock.get() + delay),
            || clock.get(),
        );
    }

    /// The last `stopped` reason an event log recorded, if any.
    fn last_stop_reason(events: &Arc<Mutex<Vec<RecordingStatusEvent>>>) -> Option<StopReason> {
        events.lock().unwrap().iter().rev().find_map(|event| match event {
            RecordingStatusEvent::Stopped { reason, .. } => Some(*reason),
            _ => None,
        })
    }

    #[test]
    fn the_deck_stopping_itself_at_end_of_tape_auto_finalizes_the_recording() {
        // Headline (issue #36): the mock deck reaches the end of the tape and
        // stops itself; the running recording auto-finalizes within the debounce
        // window, the file is saved, and the stop reason is `end_of_tape`.
        use crate::dv::TransportState;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over_stopping(long_pal_clip(50));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path.clone(), emit)
            .expect("recording attaches");

        run_until_recording_ends(&controller, &ticket, &events, Duration::from_secs(30), |_, _| {});

        assert_eq!(
            last_stop_reason(&events),
            Some(StopReason::EndOfTape),
            "the deck stopping itself finalizes with the end_of_tape reason",
        );
        assert_eq!(log.lock().unwrap().finishes, 1, "the file is finalized once");
        assert!(path.exists(), "the recording is saved");
        assert_eq!(
            controller.recording_snapshot().state,
            RecordingLifecycle::Idle,
            "the recording is detached after the auto-stop",
        );
        assert_ne!(
            controller.transport_state(),
            Some(TransportState::Playing),
            "the deck stopped itself — the auto-stop must not have rolled it again",
        );
    }

    #[test]
    fn the_auto_stop_does_not_issue_a_transport_stop() {
        // The auto-stop finalizes *without* commanding the deck (it already
        // stopped itself), so a deck that would auto-rewind at tape end is not
        // interfered with. `auto_stop_recording` on a still-Playing deck must
        // leave the transport untouched — it does not re-send Stop.
        use crate::dv::TransportState;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");
        controller.next_event(&ticket); // one real frame, so the sink opens

        let reason = controller.auto_stop_recording();

        assert_eq!(reason, Some(StopReason::EndOfTape));
        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Playing),
            "auto-stop must not send a transport Stop of its own",
        );
        assert_eq!(last_stop_reason(&events), Some(StopReason::EndOfTape));
    }

    #[test]
    fn a_user_commanded_stop_during_recording_finalizes_with_reason_manual() {
        // Scope extension (issue #36): a user Stop through the transport (not the
        // record panel's own Stop) also finalizes the recording, distinguished
        // from an end-of-tape auto-stop by the `manual` reason.
        use crate::dv::TransportCommand;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over_stopping(long_pal_clip(50));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        // After playback has run long enough for the watcher to arm, the user
        // stops the deck through the transport controls.
        run_until_recording_ends(&controller, &ticket, &events, Duration::from_secs(30), |n, ctrl| {
            if n == 30 {
                ctrl.transport(TransportCommand::Stop);
            }
        });

        assert_eq!(
            last_stop_reason(&events),
            Some(StopReason::Manual),
            "a user-commanded Stop finalizes with the manual reason, not end_of_tape",
        );
        assert_eq!(log.lock().unwrap().finishes, 1, "the file is finalized");
    }

    #[test]
    fn a_rejected_stop_does_not_mislabel_a_later_end_of_tape_as_manual() {
        // Regression (issue #36 review): a deck that *rejects* a Stop keeps
        // rolling, so a genuine end-of-tape `Stopped` that follows must still be
        // reported as end_of_tape — the rejected Stop was never actually
        // commanded through to the deck, so only an *accepted* Stop makes a stop
        // "manual". A stale "manual" latch here would mislabel the auto-stop.
        use crate::dv::{DvSignal, DvSource, TransportCommand, TransportError, TransportState};

        // Forwards everything to a real stop-at-end mock, but rejects Stop (as a
        // busy deck / driver can — #32) so the tape plays on to its end.
        struct RejectsStopSource(MockDvSource);
        impl DvSource for RejectsStopSource {
            fn next_signal(&mut self) -> DvSignal {
                self.0.next_signal()
            }
            fn transport(&mut self, command: TransportCommand) -> Result<(), TransportError> {
                if matches!(command, TransportCommand::Stop) {
                    return Err(TransportError::Rejected("deck busy".into()));
                }
                self.0.transport(command)
            }
            fn transport_state(&self) -> TransportState {
                self.0.transport_state()
            }
        }

        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller =
            PreviewController::new(Box::new(MinimalDvDecoder), Box::new(MinimalDvAudioDecoder));
        controller.set_source(Box::new(RejectsStopSource(MockDvSource::from_bytes(long_pal_clip(
            50,
        )))));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        // Part-way through, the user commands Stop but the deck rejects it and
        // keeps rolling; the tape then runs to its end and the deck stops itself.
        run_until_recording_ends(&controller, &ticket, &events, Duration::from_secs(30), |n, ctrl| {
            if n == 30 {
                assert_eq!(
                    ctrl.transport(TransportCommand::Stop),
                    Some(Err(TransportError::Rejected("deck busy".into()))),
                    "precondition: the deck rejects the Stop and keeps playing",
                );
            }
        });

        assert_eq!(
            last_stop_reason(&events),
            Some(StopReason::EndOfTape),
            "a rejected Stop must not make the genuine end-of-tape stop look manual",
        );
    }

    #[test]
    fn a_blank_mid_tape_stretch_does_not_stop_the_recording() {
        // Real tapes hold blank stretches of minutes; the recording must ride
        // through them. Sustained NoSignal while the deck stays Playing must
        // never trip the (transport-based, not signal-based) auto-stop.
        struct BlankAfterFirst {
            emitted: bool,
        }
        impl crate::dv::DvSource for BlankAfterFirst {
            fn next_signal(&mut self) -> crate::dv::DvSignal {
                if self.emitted {
                    crate::dv::DvSignal::NoSignal
                } else {
                    self.emitted = true;
                    crate::dv::DvSignal::Frame(synth::encode_frame(VideoStandard::Pal, [1, 2, 3]))
                }
            }
            fn transport(&mut self, _c: crate::dv::TransportCommand) -> Result<(), crate::dv::TransportError> {
                Ok(())
            }
            fn transport_state(&self) -> crate::dv::TransportState {
                // The deck keeps rolling through the blank — a real tape gap.
                crate::dv::TransportState::Playing
            }
        }
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller =
            PreviewController::new(Box::new(MinimalDvDecoder), Box::new(MinimalDvAudioDecoder));
        controller.set_source(Box::new(BlankAfterFirst { emitted: false }));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        // Ride two minutes of blank tape; the watcher must not fire.
        run_until_recording_ends(&controller, &ticket, &events, Duration::from_secs(120), |_, _| {});

        assert_eq!(
            last_stop_reason(&events),
            Some(StopReason::Manual),
            "a long blank stretch must not auto-stop: the only stop is the forced teardown",
        );
        assert!(
            log.lock().unwrap().video_writes >= 1,
            "the frame before the blank was recorded",
        );
    }

    #[test]
    fn a_paused_recording_is_never_auto_stopped_by_a_stopped_reading() {
        // A paused recording must not be auto-stopped, even if the deck reads
        // Stopped (pause protection on some decks drops Freeze to Stop).
        use crate::dv::TransportCommand;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over_stopping(long_pal_clip(50));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        run_until_recording_ends(&controller, &ticket, &events, Duration::from_secs(8), |n, ctrl| {
            if n == 30 {
                ctrl.pause_recording().expect("pauses");
                // Force the deck to Stopped under the paused recording.
                ctrl.transport(TransportCommand::Stop);
            }
        });

        assert_eq!(
            last_stop_reason(&events),
            Some(StopReason::Manual),
            "a paused recording is not auto-stopped; only the forced teardown finalizes it",
        );
    }

    #[test]
    fn uncommanded_shuttling_does_not_stop_the_recording() {
        // Uncommanded Rewinding/FastForwarding are tolerated: only a Stopped
        // reading counts toward the auto-stop. A deck shuttling under a running
        // recording keeps recording.
        use crate::dv::TransportCommand;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over_stopping(long_pal_clip(50));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        run_until_recording_ends(&controller, &ticket, &events, Duration::from_secs(8), |n, ctrl| {
            if n == 30 {
                ctrl.transport(TransportCommand::FastForward);
            }
        });

        assert_eq!(
            last_stop_reason(&events),
            Some(StopReason::Manual),
            "a fast-forwarding deck must not auto-stop the recording",
        );
    }

    #[test]
    fn a_source_whose_transport_reads_stopped_never_auto_stops() {
        // A source with no controllable transport reports Stopped by default
        // (the real Firewire adapter today, #32). The watcher never sees it
        // running, so it never arms and never fires: the feature is silently
        // disabled and recording behaves exactly as before.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller =
            PreviewController::new(Box::new(MinimalDvDecoder), Box::new(MinimalDvAudioDecoder));
        controller.set_source(Box::new(DeafTransportSource(MockDvSource::from_bytes(
            long_pal_clip(50),
        ))));
        let ticket = controller.begin().expect("preview begins");
        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");

        run_until_recording_ends(&controller, &ticket, &events, Duration::from_secs(15), |_, _| {});

        assert_eq!(
            last_stop_reason(&events),
            Some(StopReason::Manual),
            "a Stopped-by-default source is never auto-stopped; only the teardown finalizes it",
        );
        assert!(log.lock().unwrap().video_writes >= 1, "it still records normally");
    }

    #[test]
    fn recording_transport_state_is_none_when_idle_or_paused() {
        use crate::dv::TransportState;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = resolve_output_path(dir.path().to_str().unwrap(), "clip").expect("valid path");
        let controller = controller_over(synth::clip(VideoStandard::Pal, &[[1, 2, 3]]));
        let _ticket = controller.begin().expect("preview begins");

        assert_eq!(
            controller.recording_transport_state(),
            None,
            "nothing is recording, so there is no deck to watch",
        );

        let log = Arc::new(Mutex::new(SinkLog::default()));
        let (_events, emit) = collector();
        controller
            .attach_recording(FakeSink::new(&log), path, emit)
            .expect("recording attaches");
        assert_eq!(
            controller.recording_transport_state(),
            Some(TransportState::Playing),
            "an active recording exposes its deck's transport state to the watcher",
        );

        controller.pause_recording().expect("pauses");
        assert_eq!(
            controller.recording_transport_state(),
            None,
            "a paused recording is not watched for end of tape",
        );
    }

    #[test]
    fn stopped_event_serializes_its_reason() {
        assert_eq!(
            serde_json::to_value(RecordingStatusEvent::Stopped {
                path: "out.mp4".into(),
                reason: StopReason::EndOfTape,
            })
            .expect("serializable"),
            serde_json::json!({"state": "stopped", "path": "out.mp4", "reason": "endOfTape"}),
        );
        assert_eq!(
            serde_json::to_value(RecordingStatusEvent::Stopped {
                path: "out.mp4".into(),
                reason: StopReason::Manual,
            })
            .expect("serializable"),
            serde_json::json!({"state": "stopped", "path": "out.mp4", "reason": "manual"}),
        );
    }
}
