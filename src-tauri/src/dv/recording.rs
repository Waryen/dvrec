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
//! `start` validates the destination, builds a sink from the injected factory,
//! and attaches it to the pipeline — which requires the preview (capture)
//! stream to be running, because recording rides on the frames the preview is
//! already pulling. `stop` detaches and finalizes the sink into a complete
//! file. If the stream tears down while recording (stop_preview, source loss),
//! the loop finalizes the sink so nothing is silently lost. Transitions cross
//! to the UI as [`RecordingStatusEvent`] over a Tauri `Channel`.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::audio::AudioFrame;
use super::decoder::RgbImage;
use super::VideoStandard;

#[cfg(windows)]
mod media_foundation;

/// Platform-neutral recording port: consumes decoded frames and produces a
/// playable file. Kept minimal and object-safe so the pipeline can hold a
/// `Box<dyn RecordingSink>` and tests can substitute a fake.
///
/// `begin` is called once, lazily, when the first frame to record arrives — the
/// frame's geometry and video standard (fixing the encoder's frame size and
/// rate) are only known then, and pre-decoded envelopes (the Firewire spike)
/// carry a geometry no raw-DV standard predicts, so the sink reads it off the
/// image. Timestamps are wall-clock offsets from the first frame, derived by
/// the caller from the frame index and the standard's frame interval.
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

/// A UI-facing recording transition, pushed over the status channel. Serializes
/// as `{"state":"recording","path":…}` / `{"state":"stopped","path":…}` /
/// `{"state":"error","message":…}`.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum RecordingStatusEvent {
    /// Recording has begun; the file is being written to `path`.
    Recording { path: String },
    /// Recording finalized cleanly (explicit stop, or stream teardown).
    Stopped { path: String },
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
/// query. Serializes as `"idle"` / `"recording"`.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RecordingLifecycle {
    Idle,
    Recording,
}

/// A snapshot of the recording lifecycle, so the UI can render the right state
/// on load. camelCase for the UI.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecordingSnapshot {
    pub state: RecordingLifecycle,
    pub path: Option<String>,
}

/// Emits recording status transitions to the UI. Boxed so the pipeline can hold
/// it without a Tauri dependency; production wires it to a `Channel`.
pub type RecordingStatusEmit = Box<dyn FnMut(RecordingStatusEvent) + Send>;

/// An attached recording session, held inside the preview pipeline and driven
/// by its decode loop. Owns the sink, tracks how many frames have been written
/// (for timestamps), and carries the status emitter so the loop can report
/// teardown/failure without threading a channel through every call.
pub(crate) struct Recorder {
    sink: Box<dyn RecordingSink>,
    path: PathBuf,
    display_path: String,
    started: bool,
    frame_index: u64,
    emit: RecordingStatusEmit,
}

impl Recorder {
    pub(crate) fn new(sink: Box<dyn RecordingSink>, path: PathBuf, emit: RecordingStatusEmit) -> Self {
        let display_path = path.display().to_string();
        Recorder {
            sink,
            path,
            display_path,
            started: false,
            frame_index: 0,
            emit,
        }
    }

    /// The path being recorded to, for the lifecycle snapshot.
    pub(crate) fn path(&self) -> String {
        self.display_path.clone()
    }

    /// Announces that recording has begun (emitted once, at attach time).
    pub(crate) fn announce(&mut self) {
        (self.emit)(RecordingStatusEvent::Recording {
            path: self.display_path.clone(),
        });
    }

    /// Tees one decoded frame into the sink. On the first frame it lazily opens
    /// the sink at the frame's geometry. A write failure ends the recording:
    /// the error is surfaced, the sink is finalized best-effort (so a partial
    /// file is still closed), and [`ControlFlow::Break`] tells the caller to
    /// detach this recorder. Signal loss never reaches here — the decode loop
    /// only tees actual frames — so recording simply skips dropouts.
    pub(crate) fn write(
        &mut self,
        image: &RgbImage,
        audio: &AudioFrame,
        standard: VideoStandard,
    ) -> ControlFlow<()> {
        match self.write_inner(image, audio, standard) {
            Ok(()) => ControlFlow::Continue(()),
            Err(message) => {
                (self.emit)(RecordingStatusEvent::Error { message });
                // Best-effort close of whatever was written; the recording is
                // already lost, so a failure here is nothing more to report.
                let _ = self.sink.finish();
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
        if !self.started {
            self.sink.begin(&self.path, image, standard)?;
            self.started = true;
        }
        let timestamp = standard.frame_interval() * self.frame_index as u32;
        self.sink.write_video(image, timestamp)?;
        self.sink.write_audio(audio, timestamp)?;
        self.frame_index += 1;
        Ok(())
    }

    /// Finalizes the recording, emitting the terminal status. A clean finish
    /// reports `stopped` and returns the path; a failed finalize reports
    /// `error` and returns it, so an explicit `stop_recording` surfaces the
    /// failure to its caller.
    pub(crate) fn finish(mut self) -> Result<String, String> {
        match self.sink.finish() {
            Ok(()) => {
                (self.emit)(RecordingStatusEvent::Stopped {
                    path: self.display_path.clone(),
                });
                Ok(self.display_path)
            }
            Err(message) => {
                (self.emit)(RecordingStatusEvent::Error {
                    message: message.clone(),
                });
                Err(message)
            }
        }
    }
}

/// Characters a file name may not contain: the path separators and the
/// characters Windows forbids in a file name. The app records on Windows, so we
/// reject the Windows-illegal set everywhere for a consistent, portable name.
const ILLEGAL_NAME_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// The extension every recording is written with.
const OUTPUT_EXTENSION: &str = ".mp4";

/// Validates the destination folder and file name and resolves the final output
/// path (`destination_folder / file_name.mp4`), returning a clear message for
/// every rejection the UI can show. Rejects: a missing / non-directory /
/// read-only destination; an empty name; a name carrying a path separator or
/// other illegal character; and a name whose target file already exists (never
/// overwrites — duplicate names are the caller's to resolve). The `.mp4`
/// extension is appended, but not doubled if the user already typed it.
pub fn resolve_output_path(destination_folder: &str, file_name: &str) -> Result<PathBuf, String> {
    let folder = Path::new(destination_folder);
    let metadata = std::fs::metadata(folder).map_err(|_| {
        format!("destination folder does not exist: {destination_folder}")
    })?;
    if !metadata.is_dir() {
        return Err(format!("destination is not a folder: {destination_folder}"));
    }
    // Reject a read-only folder up front, rather than failing deep in the sink
    // after the UI has been told recording started. `readonly()` reads the mode
    // bits, so a `0o555` folder is refused regardless of the running uid.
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
    if path.exists() {
        return Err(format!(
            "a file already exists at {} — choose a different name",
            path.display()
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::audio::MinimalDvAudioDecoder;
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::mock_source::MockDvSource;
    use crate::dv::preview::{run_preview_stream, PreviewController, PreviewTicket, StreamMessage};
    use crate::dv::synth;
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    /// What a [`FakeSink`] recorded about a session, shared with the test.
    #[derive(Default)]
    struct SinkLog {
        begins: usize,
        video_writes: usize,
        audio_writes: usize,
        finishes: usize,
        begun_path: Option<PathBuf>,
    }

    /// A test double for [`RecordingSink`] that both records its calls *and*
    /// writes real bytes to the path, so the "a file lands at the chosen path"
    /// behaviour is genuinely exercised, not just asserted on a mock counter.
    struct FakeSink {
        log: Arc<Mutex<SinkLog>>,
        fail_on_write: bool,
    }

    impl FakeSink {
        fn new(log: &Arc<Mutex<SinkLog>>) -> Box<FakeSink> {
            Box::new(FakeSink {
                log: Arc::clone(log),
                fail_on_write: false,
            })
        }

        fn failing(log: &Arc<Mutex<SinkLog>>) -> Box<FakeSink> {
            Box::new(FakeSink {
                log: Arc::clone(log),
                fail_on_write: true,
            })
        }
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
            std::fs::write(path, b"\0\0\0\x18ftypmp42").map_err(|e| e.to_string())?;
            let mut log = self.log.lock().unwrap();
            log.begins += 1;
            log.begun_path = Some(path.to_path_buf());
            Ok(())
        }

        fn write_video(&mut self, _image: &RgbImage, _timestamp: Duration) -> Result<(), String> {
            if self.fail_on_write {
                return Err("simulated encoder failure".to_string());
            }
            self.log.lock().unwrap().video_writes += 1;
            Ok(())
        }

        fn write_audio(&mut self, _audio: &AudioFrame, _timestamp: Duration) -> Result<(), String> {
            self.log.lock().unwrap().audio_writes += 1;
            Ok(())
        }

        fn finish(&mut self) -> Result<(), String> {
            self.log.lock().unwrap().finishes += 1;
            Ok(())
        }
    }

    fn controller_over(clip: Vec<u8>) -> PreviewController {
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
                    path: path.display().to_string()
                },
            ],
        );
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
        let dir = tempfile::tempdir().expect("temp dir");
        let base = dir.path().to_str().unwrap();

        let plain = resolve_output_path(base, "holiday").unwrap();
        assert_eq!(plain.file_name().unwrap(), "holiday.mp4");

        let typed = resolve_output_path(base, "holiday.mp4").unwrap();
        assert_eq!(
            typed.file_name().unwrap(),
            "holiday.mp4",
            "a name that already ends in .mp4 must not become .mp4.mp4",
        );

        let upper = resolve_output_path(base, "holiday.MP4").unwrap();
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
}
