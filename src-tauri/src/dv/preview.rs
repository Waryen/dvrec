//! Preview transport: decoded frames are JPEG-encoded and pushed to the UI as
//! individual JPEG frames over a Tauri IPC `Channel`, which the webview turns
//! into per-frame blob URLs on an `<img>` (ADR-0005, superseding the MJPEG
//! design of ADR-0003 — Tauri's custom-scheme responder delivers only a single
//! finite body, so it cannot stream continuously). A second channel carries
//! [`PreviewStatus`] transitions (geometry, signal loss, teardown) so the UI
//! renders signal loss as a state instead of freezing on a stale frame.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use image::{codecs::jpeg::JpegEncoder, ExtendedColorType};
use serde::Serialize;

use super::audio::{AudioFrame, DvAudioDecoder};
use super::decoder::RgbImage;
use super::metadata::{extract_recorded_datetime, RecordedDatetime};
use super::pacing::FramePacer;
use super::recording::{
    Recorder, RecordingLifecycle, RecordingOutcome, RecordingSink, RecordingSnapshot,
    RecordingStatusEmit, StopReason,
};
use super::{DvDecoder, DvSignal, DvSource, TransportCommand, TransportError, TransportState, VideoStandard};

/// Encodes a decoded frame as JPEG bytes for the preview stream.
pub fn encode_jpeg(image: &RgbImage) -> Vec<u8> {
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg)
        .encode(
            &image.pixels,
            image.width as u32,
            image.height as u32,
            ExtendedColorType::Rgb8,
        )
        .expect("encoding an in-memory RGB8 buffer cannot fail");
    jpeg
}

/// The source → decode → JPEG stage a running preview pulls frames through.
/// The source slot is empty until one is selected (issue #4) and can be
/// swapped live, which is how the preview switches to a newly selected source.
struct Pipeline {
    source: Option<Box<dyn DvSource + Send>>,
    decoder: Box<dyn DvDecoder + Send>,
    audio_decoder: Box<dyn DvAudioDecoder + Send>,
}

/// Admits the one streaming loop a [`PreviewController::begin`] call started.
/// A ticket from before a stop/restart is *stale*: the controller answers its
/// polls with [`PreviewEvent::Stopped`], so a lingering streamer thread dies
/// instead of double-pumping frames next to its successor.
#[derive(Debug)]
pub struct PreviewTicket {
    generation: u64,
}

/// One poll of a running preview, as consumed by the streaming loop.
#[derive(Debug, PartialEq)]
pub enum PreviewEvent {
    /// The next preview frame, JPEG-encoded, plus the standard it was decoded
    /// at (which fixes the pacing interval and the geometry the UI reports),
    /// and the audio decoded from the same DV frame — a DV frame interleaves
    /// its slice of audio with its video, so they travel together.
    Frame {
        jpeg: Vec<u8>,
        standard: VideoStandard,
        audio: AudioFrame,
    },
    /// The source is present but currently carries no usable signal (no tape,
    /// stopped deck, dropout). The preview stays running and keeps polling.
    NoSignal,
    /// The preview is stopped, the source slot is empty, or the ticket is
    /// stale: the streaming loop must tear down.
    Stopped,
}

/// UI-facing stream state, pushed over the status channel on every
/// transition. Serializes as `{"state": "signal", "width": …}` /
/// `{"state": "noSignal"}` / `{"state": "stopped"}`.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum PreviewStatus {
    Signal {
        width: usize,
        height: usize,
        standard: &'static str,
    },
    NoSignal,
    Stopped,
}

impl PreviewStatus {
    pub fn signal(standard: VideoStandard) -> Self {
        PreviewStatus::Signal {
            width: standard.width(),
            height: standard.height(),
            standard: standard.label(),
        }
    }
}

/// Drives the preview lifecycle. Shared (cheaply cloneable) between the
/// `start_preview`/`stop_preview` commands and the streaming thread, which
/// polls [`PreviewController::next_event`] at frame rate until it yields
/// [`PreviewEvent::Stopped`].
#[derive(Clone)]
pub struct PreviewController {
    running: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    pipeline: Arc<Mutex<Pipeline>>,
    /// The attached recording session (issue #8), on its *own* lock rather than
    /// inside `pipeline` (ADR-0004 tee). The decode runs under the pipeline
    /// lock, which is then released before the frame is teed into the sink
    /// under only this lock — so the two blocking Media Foundation round-trips
    /// per frame (and a seconds-long finalize on a write error) never stall the
    /// IPC commands (`transport_command`, `recording_state`, `stop_recording`,
    /// `select_dv_source`) that contend on the pipeline lock. The two locks are
    /// never held at once, so there is no ordering hazard.
    recording: Arc<Mutex<Option<Recorder>>>,
    /// The cassette's recorded date/time (issue #11), read from the most
    /// recent frame that carried valid REC DATE/REC TIME packs. On its own
    /// lock so the `cassette_metadata` IPC command never contends on the
    /// pipeline lock's decode work. Every write *and* reset happens while the
    /// pipeline lock is held (this lock is a leaf, taken momentarily inside
    /// it) — that ordering is what makes a source swap's reset final: a
    /// streamer that already decoded a frame from the old source stashes and
    /// releases before `set_source` clears, never after.
    recorded_datetime: Arc<Mutex<Option<RecordedDatetime>>>,
    /// Whether the most recent transport command *we* issued through
    /// [`PreviewController::transport`] was a Stop (issue #36). Every transport
    /// command — user presses, and our own roll/freeze/stop couplings — flows
    /// through that one method, so this latches "did we ask the deck to stop?".
    /// The end-of-tape watcher reads it to label an observed `Stopped` as a
    /// `manual` stop (we commanded it) versus an `end_of_tape` auto-stop (the
    /// deck stopped itself). An atomic so the streaming loop can read it without
    /// contending on either the pipeline or recording lock.
    commanded_stop: Arc<AtomicBool>,
}

impl PreviewController {
    /// Builds a controller with an empty source slot; frames only flow once a
    /// source is selected via [`PreviewController::set_source`]. Video and
    /// audio are decoded by their own seams (ADR-0002), both fed from the same
    /// DV frame.
    pub fn new(
        decoder: Box<dyn DvDecoder + Send>,
        audio_decoder: Box<dyn DvAudioDecoder + Send>,
    ) -> Self {
        PreviewController {
            running: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
            pipeline: Arc::new(Mutex::new(Pipeline {
                source: None,
                decoder,
                audio_decoder,
            })),
            recording: Arc::new(Mutex::new(None)),
            recorded_datetime: Arc::new(Mutex::new(None)),
            commanded_stop: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Starts the preview and admits one streaming loop, or `None` when a
    /// stream is already running (the compare-exchange makes two racing
    /// `start_preview` calls admit exactly one streamer). A fresh session
    /// starts with no recorded datetime (issue #11) — the previous session's
    /// timestamp must not leak into a new one, e.g. after switching tapes.
    pub fn begin(&self) -> Option<PreviewTicket> {
        self.running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // The reset happens under the pipeline lock, *after* the generation
        // bump: a stale streamer still inside `next_event` either stashes
        // before this clear (wiped here) or re-checks ownership under the
        // lock and skips (its ticket is now stale). Without the lock, its
        // stash could land after this clear and leak into the new session.
        {
            let _pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
            *self
                .recorded_datetime
                .lock()
                .expect("recorded datetime lock poisoned") = None;
        }
        Some(PreviewTicket { generation })
    }

    /// Stops the preview. Stopping is a deterministic, user-intent teardown, so
    /// it also finalizes any attached recording into a complete file — a
    /// recording must never silently ride across a stop/restart of the preview
    /// it depends on. The finalize runs outside the pipeline lock.
    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.finalize_attached();
    }

    /// Teardown from inside a streaming loop (its channel closed): stops the
    /// preview only if this ticket's stream is still the current one, so a
    /// stale streamer's death cannot kill its successor.
    pub fn release(&self, ticket: &PreviewTicket) {
        if self.owns(ticket) {
            self.stop();
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn owns(&self, ticket: &PreviewTicket) -> bool {
        self.generation.load(Ordering::SeqCst) == ticket.generation
    }

    /// Swaps the selected source into the pipeline; a running preview switches
    /// to it on the next frame. A source change ends any in-progress recording
    /// cleanly first (issue #8): the new source may differ in standard or
    /// geometry, which the pinned encoder cannot accept, so we finalize the
    /// current file rather than corrupt it by feeding wrong-size buffers. The
    /// finalize runs before the pipeline lock is taken (the two locks are never
    /// held at once).
    pub fn set_source(&self, source: Box<dyn DvSource + Send>) {
        self.finalize_attached();
        {
            let mut pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
            pipeline.source = Some(source);
            // A new source may carry a different tape (or none) — the old
            // source's recorded datetime (issue #11) must not carry over.
            // Cleared in the same critical section as the swap: a streamer
            // that already decoded an old-source frame stashes under this
            // same lock, so its stash can only land *before* this clear.
            *self
                .recorded_datetime
                .lock()
                .expect("recorded datetime lock poisoned") = None;
        }
    }

    /// Empties the source slot (the active source disappeared) and stops the
    /// preview so it doesn't sit frozen on a stale frame. `stop` finalizes any
    /// attached recording, so losing the source closes the file cleanly.
    pub fn clear_source(&self) {
        {
            let mut pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
            pipeline.source = None;
        }
        self.stop();
    }

    pub fn has_source(&self) -> bool {
        let pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
        pipeline.source.is_some()
    }

    /// Drives the active source's tape transport (issue #7) and returns the
    /// resulting state, or `None` when no source is selected. A source that
    /// cannot deliver the command reports why (issue #32) — the state readout
    /// then stays on what the source actually reports rather than what the
    /// press assumed. Transport works whether or not the preview is streaming
    /// — it acts on the source, which lives in the pipeline from the moment
    /// it is selected.
    pub fn transport(
        &self,
        command: TransportCommand,
    ) -> Option<Result<TransportState, TransportError>> {
        let mut pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
        let source = pipeline.source.as_mut()?;
        let result = source.transport(command);
        // Latch whether *we* asked the deck to stop (issue #36), so a later
        // observed `Stopped` can be told apart from the deck stopping itself at
        // the end of the tape. Only a command the deck *accepted* updates the
        // latch: a rejected Stop never halts the deck, so it must not make a
        // genuine later end-of-tape `Stopped` look manual; and any accepted
        // non-Stop command (Play / Pause / shuttle) clears it — the deck is no
        // longer stopped at our request.
        if result.is_ok() {
            self.commanded_stop
                .store(matches!(command, TransportCommand::Stop), Ordering::SeqCst);
        }
        Some(result.map(|()| source.transport_state()))
    }

    /// The active source's current transport state, or `None` when no source
    /// is selected.
    pub fn transport_state(&self) -> Option<TransportState> {
        let pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
        pipeline.source.as_ref().map(|source| source.transport_state())
    }

    /// Polls the pipeline for the ticket's next event: a decoded frame,
    /// explicit signal loss, or teardown (stopped / no source / stale ticket).
    ///
    /// The source read + decode happen under the pipeline lock, which is then
    /// released *before* the frame is teed into the recording sink — the tee's
    /// two blocking Media Foundation round-trips (and a slow finalize on a write
    /// error) must not stall the IPC commands that contend on the pipeline lock.
    pub fn next_event(&self, ticket: &PreviewTicket) -> PreviewEvent {
        if !self.is_running() || !self.owns(ticket) {
            return PreviewEvent::Stopped;
        }
        // Decode under the pipeline lock, then drop it before touching the sink.
        let decoded = {
            let mut pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
            let Some(source) = pipeline.source.as_mut() else {
                return PreviewEvent::Stopped;
            };
            match source.next_signal() {
                DvSignal::NoSignal => None,
                DvSignal::Frame(frame) => {
                    let image = pipeline.decoder.decode(&frame);
                    let audio = pipeline.audio_decoder.decode(&frame);
                    // The decoded geometry outranks the raw byte length: it
                    // stays correct even when a decoder falls back to a
                    // default geometry for input whose own length classifies
                    // as neither standard (see `VideoStandard::of_image`).
                    let standard = VideoStandard::of_image(&image)
                        .or_else(|| VideoStandard::of_frame(&frame))
                        .unwrap_or(VideoStandard::Pal);
                    let datetime = extract_recorded_datetime(&frame);
                    // Only a frame that actually carries valid packs updates
                    // the snapshot (issue #11) — a frame without them (most
                    // tapes) leaves the last-seen value in place, so it
                    // survives dropouts and frames whose packs simply weren't
                    // repeated. Stashed under the pipeline lock with a fresh
                    // ownership check, so it serializes with the resets in
                    // `begin`/`set_source` — a stale streamer's stash can
                    // never land after (and survive) a reset.
                    if datetime.is_some() && self.owns(ticket) {
                        *self
                            .recorded_datetime
                            .lock()
                            .expect("recorded datetime lock poisoned") = datetime;
                    }
                    Some((image, audio, standard, datetime))
                }
            }
        };
        let Some((image, audio, standard, datetime)) = decoded else {
            return PreviewEvent::NoSignal;
        };
        let jpeg = encode_jpeg(&image);
        // Tee the same decoded frame into the recording sink (ADR-0004): one
        // decode feeds both preview and recording. A write failure detaches the
        // recorder (it has already reported the error); the failed recorder is
        // then finalized *outside* the lock via `abandon`, so the blocking sink
        // finalize can't stall an IPC command. The preview stream is unaffected.
        let failed = {
            let mut recording = self.recording.lock().expect("recording lock poisoned");
            let broke = recording
                .as_mut()
                .is_some_and(|recorder| recorder.write(&image, &audio, standard, datetime).is_break());
            if broke {
                recording.take()
            } else {
                None
            }
        };
        if let Some(recorder) = failed {
            recorder.abandon();
        }
        PreviewEvent::Frame {
            jpeg,
            standard,
            audio,
        }
    }

    /// Attaches a recording sink to the running pipeline (issue #8): the decode
    /// loop tees each frame into it. Recording rides on the capture stream, so
    /// it requires an active source and a running preview — otherwise there are
    /// no frames to record, and we refuse with a message the UI can show rather
    /// than opening a file that never fills. Refuses a second concurrent
    /// recording. On success the sink is armed, `recording` status emitted, and
    /// the tape **rolled** (`TransportCommand::Play`, issue #33): recording a
    /// tape is a single action, so the deck plays without a separate transport
    /// press. A source that rejects the roll (no controllable transport, or a
    /// deck refusal — issue #32) records exactly as before: the coupling is
    /// best-effort, never a gate.
    pub fn attach_recording(
        &self,
        sink: Box<dyn RecordingSink>,
        path: PathBuf,
        emit: RecordingStatusEmit,
    ) -> Result<(), String> {
        if !self.is_running() {
            return Err("Start the preview before recording".into());
        }
        {
            let pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
            if pipeline.source.is_none() {
                return Err("no DV source selected — scan for sources and select one".into());
            }
        }
        {
            let mut recording = self.recording.lock().expect("recording lock poisoned");
            if recording.is_some() {
                return Err("a recording is already in progress".into());
            }
            // Seed the recorder with the datetime already detected this session
            // (issue #11): the tape position where the captured footage *starts*.
            // If none is known yet (packs are not guaranteed before the first
            // written frame), the tee latches the first frame that carries them —
            // see `Recorder::write`. Deliberately not a live handle: the value
            // must not drift toward the *end* of the footage as later frames
            // update the session snapshot.
            let initial_datetime = *self
                .recorded_datetime
                .lock()
                .expect("recorded datetime lock poisoned");
            let mut recorder = Recorder::new(sink, path, emit, initial_datetime);
            recorder.announce();
            *recording = Some(recorder);
        }
        // A newly attached recording has not been commanded to stop (issue
        // #36): reset the latch so its end-of-tape watch starts from a clean
        // slate even if the roll below is rejected by a deaf transport (#32).
        self.commanded_stop.store(false, Ordering::SeqCst);
        // Roll the tape (issue #33). Issued with the recording lock released —
        // `transport` takes the pipeline lock, and the two are never held at
        // once (same discipline as `pause_recording`/`resume_recording`).
        let _ = self.transport(TransportCommand::Play);
        Ok(())
    }

    /// Stops an in-progress recording: detaches the sink and finalizes it into a
    /// complete file, returning where it landed. Errors when nothing is
    /// recording, or when the finalize fails / no frame was ever captured (the
    /// error is surfaced to the caller and on the status channel). The sink is
    /// finalized *outside* the recording lock so a slow mux finalize does not
    /// stall the preview or the IPC commands.
    ///
    /// It also **stops the tape** (`TransportCommand::Stop`, issue #33), so the
    /// deck doesn't keep rolling after the file is finalized — even when the
    /// user started playback manually before recording: one predictable rule,
    /// no hidden state about who started the tape. The Stop is issued before
    /// the (possibly slow) finalize, so the tape halts promptly; the recorder
    /// is already detached, so no extra footage can land in the file either
    /// way. A rejected stop (nothing recording) leaves the transport alone, and
    /// so do the *implicit* teardowns that finalize via `finalize_attached`
    /// (preview stop, source swap, source loss) — there the recording ends as
    /// a side effect of an action with its own transport expectations, not by
    /// the user pressing Stop in the RECORDING panel.
    pub fn stop_recording(&self) -> Result<RecordingOutcome, String> {
        let recorder = self
            .recording
            .lock()
            .expect("recording lock poisoned")
            .take();
        match recorder {
            Some(recorder) => {
                let _ = self.transport(TransportCommand::Stop);
                recorder
                    .finish(StopReason::Manual)
                    .map(|path| RecordingOutcome { path })
            }
            None => Err("no recording is in progress".into()),
        }
    }

    /// Finalizes any attached recording, taking it under the recording lock and
    /// finishing it outside so a slow mux finalize does not stall a lock IPC
    /// commands take. A no-op when nothing is recording. Used by the
    /// deterministic teardowns (`stop`, `set_source`, `clear_source`).
    fn finalize_attached(&self) {
        let recorder = self
            .recording
            .lock()
            .expect("recording lock poisoned")
            .take();
        if let Some(recorder) = recorder {
            let _ = recorder.finish(StopReason::Manual);
        }
    }

    /// The transport state of a source that is *actively recording* (recording
    /// attached and not paused), or `None` when nothing is actively recording
    /// (issue #36). The end-of-tape watcher polls this: `None` disarms it, a
    /// non-`Stopped` state arms it, and a sustained `Stopped` fires the
    /// auto-stop. Reads the recording flag and the transport state under their
    /// own locks in turn — never both at once — preserving the invariant that
    /// the pipeline and recording locks are never held together.
    pub fn recording_transport_state(&self) -> Option<TransportState> {
        let actively_recording = {
            let recording = self.recording.lock().expect("recording lock poisoned");
            matches!(recording.as_ref(), Some(recorder) if !recorder.is_paused())
        };
        if !actively_recording {
            return None;
        }
        self.transport_state()
    }

    /// Finalizes an in-progress recording because the deck stopped under it
    /// (issue #36), **without** issuing a transport Stop — the deck has already
    /// stopped itself (end of tape) or been stopped by the user, so re-sending
    /// Stop is at best redundant and at worst interferes with a deck that
    /// auto-rewinds at tape end. The stop reason is `manual` when the halt
    /// traces to a Stop we commanded, `end_of_tape` otherwise (the deck stopped
    /// on its own). Returns the reason it finalized with, or `None` when nothing
    /// was recording (a stop raced ahead of the watcher). The finalize runs
    /// outside the recording lock, like every other terminal path.
    pub fn auto_stop_recording(&self) -> Option<StopReason> {
        let recorder = self
            .recording
            .lock()
            .expect("recording lock poisoned")
            .take()?;
        let reason = if self.commanded_stop.load(Ordering::SeqCst) {
            StopReason::Manual
        } else {
            StopReason::EndOfTape
        };
        let _ = recorder.finish(reason);
        Some(reason)
    }

    /// Pauses the in-progress recording (issue #9): the tee keeps consuming
    /// frames from the pipeline but they are written to nothing, so paused
    /// wall-clock time never lands in the output file (see the [`Recorder`]
    /// doc for why that alone is a correct pause).
    ///
    /// It also **freezes the tape deck** (`TransportCommand::Pause`): if the
    /// tape kept rolling while the recording was paused, the footage playing
    /// through the paused stretch would be skipped past and lost from the file.
    /// Freezing the deck holds the read position at the pause point, so
    /// resuming continues from exactly the same footage with nothing missed.
    ///
    /// Mirrors the locking discipline of [`PreviewController::stop_recording`]:
    /// the recorder is mutated and its status emitted under the recording lock,
    /// which is released *before* the transport command is issued (that takes
    /// the pipeline lock) — the two locks are never held at once.
    pub fn pause_recording(&self) -> Result<(), String> {
        {
            let mut recording = self.recording.lock().expect("recording lock poisoned");
            let Some(recorder) = recording.as_mut() else {
                return Err("no recording is in progress".into());
            };
            if recorder.is_paused() {
                return Err("recording is already paused".into());
            }
            recorder.pause();
        }
        // Freeze the tape so it does not roll on past footage that would never
        // be recorded. `transport` is a no-op when no source is selected, but a
        // running recording always has one.
        let _ = self.transport(TransportCommand::Pause);
        Ok(())
    }

    /// Resumes a paused recording (issue #9), re-announcing `Recording` on the
    /// status channel — there is no distinct "resumed" event — and **rolls the
    /// tape again** (`TransportCommand::Play`), the counterpart to the deck
    /// freeze [`PreviewController::pause_recording`] applied. The deck resumes
    /// from where it was frozen, so capture continues into the same footage
    /// with no gap. Same locking discipline as `pause_recording`: the recorder
    /// is mutated under the recording lock, released before the transport
    /// command takes the pipeline lock.
    pub fn resume_recording(&self) -> Result<(), String> {
        {
            let mut recording = self.recording.lock().expect("recording lock poisoned");
            let Some(recorder) = recording.as_mut() else {
                return Err("no recording is in progress".into());
            };
            if !recorder.is_paused() {
                return Err("recording is not paused".into());
            }
            recorder.resume();
        }
        let _ = self.transport(TransportCommand::Play);
        Ok(())
    }

    /// Finalizes an in-progress recording as a *streaming loop* tears down
    /// (closed channel, observed stop), but only when the exiting loop still
    /// owns the current generation. A stale detached loop — one whose preview
    /// was stopped and restarted, possibly with a fresh recording now attached
    /// under the new generation — must not finalize its successor's recording,
    /// so it skips the finalize entirely (issue #8). A no-op when nothing is
    /// recording.
    pub fn finalize_recording(&self, ticket: &PreviewTicket) {
        if self.owns(ticket) {
            self.finalize_attached();
        }
    }

    /// The current recording lifecycle, so the UI can render the right state on
    /// load. A paused recorder still has a `path` — it's the same in-progress
    /// file, just not currently being written to.
    pub fn recording_snapshot(&self) -> RecordingSnapshot {
        let recording = self.recording.lock().expect("recording lock poisoned");
        match recording.as_ref() {
            Some(recorder) => {
                let state = if recorder.is_paused() {
                    RecordingLifecycle::Paused
                } else {
                    RecordingLifecycle::Recording
                };
                RecordingSnapshot {
                    state,
                    path: Some(recorder.path()),
                    recorded_ms: recorder.recorded_duration().as_millis() as u64,
                }
            }
            None => RecordingSnapshot {
                state: RecordingLifecycle::Idle,
                path: None,
                recorded_ms: 0,
            },
        }
    }

    /// The cassette's recorded date/time (issue #11), so the UI can render
    /// it once the preview has decoded a frame that carries it. `None`
    /// until the first such frame in this session, or when the source's
    /// tape (or the tape stretch played so far) carries no cassette
    /// metadata at all — most consumer tapes carry none, so this is an
    /// expected steady state, not an error.
    pub fn recorded_datetime(&self) -> Option<RecordedDatetime> {
        *self
            .recorded_datetime
            .lock()
            .expect("recorded datetime lock poisoned")
    }
}

/// What the streaming loop pushes to the UI: JPEG bytes on the frame channel,
/// interleaved-stereo PCM (little-endian i16) on the audio channel, and status
/// transitions on the status channel.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamMessage {
    Frame(Vec<u8>),
    Audio(Vec<u8>),
    Status(PreviewStatus),
}

/// The receiving end of the stream went away (webview closed the channel).
#[derive(Debug)]
pub struct ChannelClosed;

/// While the signal stays lost, re-assert the unchanged `NoSignal` status at
/// least this often. A `send` is the only way to notice the webview closed;
/// without a periodic probe a stream that loses signal and then loses its
/// channel would poll forever with `running` stuck true, and no later
/// `start_preview` could revive the preview (its `begin` would keep failing).
/// The frontend dedupes an unchanged status, so the heartbeat is invisible —
/// it exists only to test channel liveness across a sustained dropout.
const NO_SIGNAL_LIVENESS_INTERVAL: Duration = Duration::from_millis(500);

/// How often the streaming loop polls the deck's transport state while a
/// recording is attached, watching for the deck stopping itself at the end of
/// the tape (issue #36). ~1 s matches the cadence `TransportPanel` already
/// polls at; the exact value is guidance, not spec — a second of latency is
/// invisible because a stopped deck is feeding nothing to record anyway.
const TRANSPORT_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Consecutive `Stopped` reads (at [`TRANSPORT_POLL_INTERVAL`]) before the
/// end-of-tape auto-stop fires (issue #36). Debounces mode-transition flicker
/// and the adapter mapping unknown transport modes to `Stopped`
/// (`firewire.rs`): a real end of tape holds `Stopped`, a flicker does not.
const AUTO_STOP_STOPPED_READS: u32 = 3;

/// Watches an attached recording for the deck stopping itself at the end of the
/// tape (issue #36), and finalizes the recording when it does. Polled once per
/// [`TRANSPORT_POLL_INTERVAL`] from the preview streaming loop.
///
/// Detection is transport-based, never signal-based: real tapes hold blank
/// stretches of minutes that the recording must ride through, so a `NoSignal`
/// timeout would truncate them. Instead it fires only on a sustained
/// `TransportState::Stopped` under an *actively recording* deck.
///
/// It arms only after seeing the deck in a non-`Stopped` state, so a source
/// that reports `Stopped` by default (no controllable transport — the real
/// Firewire adapter today, #32) never trips it: the feature is silently
/// disabled for a deck whose state can't be read as running. Uncommanded
/// `Rewinding`/`FastForwarding` keep it armed (a deck that auto-rewinds at tape
/// end fires when the rewind lands on `Stopped`); only `Stopped` counts toward
/// the debounce.
struct EndOfTapeWatch {
    last_poll: Instant,
    /// Consecutive `Stopped` reads so far, toward [`AUTO_STOP_STOPPED_READS`].
    stopped_reads: u32,
    /// Whether the deck has been seen running (any non-`Stopped` state) since
    /// the last reset — the guard that keeps a stuck-`Stopped` source from ever
    /// firing.
    armed: bool,
}

impl EndOfTapeWatch {
    fn new(now: Instant) -> Self {
        EndOfTapeWatch {
            last_poll: now,
            stopped_reads: 0,
            armed: false,
        }
    }

    /// Polls the deck's transport state at most once per interval and finalizes
    /// the recording when a sustained `Stopped` is observed under an armed,
    /// actively-recording deck. A no-op between poll ticks and whenever nothing
    /// is actively recording.
    fn poll(&mut self, controller: &PreviewController, now: Instant) {
        if now.saturating_duration_since(self.last_poll) < TRANSPORT_POLL_INTERVAL {
            return;
        }
        self.last_poll = now;
        match controller.recording_transport_state() {
            // Not actively recording (idle or paused): disarm so a pause that
            // drops the deck to Stopped can't accumulate reads, and a fresh
            // recording re-arms from scratch.
            None => self.reset(),
            Some(TransportState::Stopped) => {
                if self.armed {
                    self.stopped_reads += 1;
                    if self.stopped_reads >= AUTO_STOP_STOPPED_READS {
                        controller.auto_stop_recording();
                        self.reset();
                    }
                }
            }
            // The deck is running (or shuttling): arm the watch and clear any
            // partial streak — a stretch of Stopped must be *consecutive*.
            Some(_) => {
                self.armed = true;
                self.stopped_reads = 0;
            }
        }
    }

    fn reset(&mut self) {
        self.armed = false;
        self.stopped_reads = 0;
    }
}

/// The preview streaming loop: polls `controller` for events, emits frames
/// and status *transitions* (not per-tick repeats), and paces on the frame
/// standard's deadline grid. Injected `sleep`/`now` keep it testable against
/// a simulated clock at full rate; production passes `thread::sleep` and
/// `Instant::now`. Returns when the preview stops or the channel closes,
/// releasing the stream in the latter case so a new one can begin.
pub fn run_preview_stream(
    controller: &PreviewController,
    ticket: &PreviewTicket,
    mut emit: impl FnMut(StreamMessage) -> Result<(), ChannelClosed>,
    mut sleep: impl FnMut(Duration),
    now: impl Fn() -> Instant,
) {
    let mut pacer = FramePacer::new(VideoStandard::Pal.frame_interval());
    let mut last_status: Option<PreviewStatus> = None;
    let mut last_emit = now();
    // Watches an attached recording for the deck stopping itself at end of tape
    // (issue #36) and auto-finalizes it. Polled every tick; it self-throttles to
    // ~1 s and is inert whenever nothing is actively recording.
    let mut end_of_tape = EndOfTapeWatch::new(now());
    // One exit shape for every teardown path, so a future path can't forget to
    // close out the recording. `finalize_recording` is generation-scoped, so a
    // stale loop's exit never finalizes its successor's recording; `release`
    // (channel-closed paths only) is likewise a no-op for a stale ticket.
    let teardown = |release: bool| {
        controller.finalize_recording(ticket);
        if release {
            controller.release(ticket);
        }
    };
    loop {
        // Watch for the deck stopping under an active recording (issue #36),
        // before handling this tick's frame. Self-throttled to the poll
        // interval; a fired auto-stop finalizes on the recording's own status
        // channel and leaves the preview loop running (a stopped deck simply
        // yields NoSignal from here on).
        end_of_tape.poll(controller, now());
        let event = controller.next_event(ticket);
        let status = match &event {
            PreviewEvent::Stopped => PreviewStatus::Stopped,
            PreviewEvent::NoSignal => PreviewStatus::NoSignal,
            PreviewEvent::Frame { standard, .. } => PreviewStatus::signal(*standard),
        };
        // Emit on a real transition, or — while the signal is lost — as a
        // periodic liveness probe, so a webview that closes mid-dropout is
        // detected and the stream released instead of polling forever.
        let is_transition = last_status.as_ref() != Some(&status);
        let liveness_due = matches!(event, PreviewEvent::NoSignal)
            && now().saturating_duration_since(last_emit) >= NO_SIGNAL_LIVENESS_INTERVAL;
        if is_transition || liveness_due {
            if emit(StreamMessage::Status(status.clone())).is_err() {
                teardown(true);
                return;
            }
            last_status = Some(status);
            last_emit = now();
        }
        match event {
            PreviewEvent::Stopped => {
                // The stream is ending; close out any recording riding on it.
                teardown(false);
                return;
            }
            PreviewEvent::NoSignal => {
                // Keep polling for recovery at frame cadence — losing the
                // signal must not turn the loop into a busy spin.
                sleep(pacer.delay_until_next(now()));
            }
            PreviewEvent::Frame {
                jpeg,
                standard,
                audio,
            } => {
                pacer.set_interval(standard.frame_interval());
                if emit(StreamMessage::Frame(jpeg)).is_err() {
                    teardown(true);
                    return;
                }
                // The frame's audio rides alongside it, so the webview plays it
                // paced by the same real-time loop the video is (ADR-0007) —
                // A/V stay aligned without a shared clock.
                if emit(StreamMessage::Audio(audio.to_le_bytes())).is_err() {
                    teardown(true);
                    return;
                }
                last_emit = now();
                sleep(pacer.delay_until_next(now()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::audio::{render_tone, MinimalDvAudioDecoder};
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::mock_source::MockDvSource;
    use crate::dv::test_support::{assert_close, source_of, top_left_pixel};
    use crate::dv::{synth, VideoStandard};
    use std::cell::{Cell, RefCell};
    use std::time::{Duration, Instant};

    fn new_controller() -> PreviewController {
        PreviewController::new(
            Box::new(MinimalDvDecoder),
            Box::new(MinimalDvAudioDecoder),
        )
    }

    fn controller_with(source: Box<MockDvSource>) -> PreviewController {
        let controller = new_controller();
        controller.set_source(source);
        controller
    }

    fn controller() -> PreviewController {
        controller_with(source_of([1, 2, 3]))
    }

    /// A source whose clip alternates a red frame, two dropout slots, and a
    /// green frame — the signal-loss/recovery script used across these tests.
    fn dropout_source() -> Box<MockDvSource> {
        let mut clip = synth::encode_frame(VideoStandard::Pal, [200, 40, 40])
            .as_bytes()
            .to_vec();
        clip.extend_from_slice(synth::encode_dropout(VideoStandard::Pal).as_bytes());
        clip.extend_from_slice(synth::encode_dropout(VideoStandard::Pal).as_bytes());
        clip.extend_from_slice(
            synth::encode_frame(VideoStandard::Pal, [40, 200, 40]).as_bytes(),
        );
        Box::new(MockDvSource::from_bytes(clip))
    }

    fn frame_pixel(event: PreviewEvent) -> [u8; 3] {
        match event {
            PreviewEvent::Frame { jpeg, .. } => top_left_pixel(&jpeg),
            other => panic!("expected a frame, got {other:?}"),
        }
    }

    #[test]
    fn is_stopped_without_a_source() {
        let controller = new_controller();

        assert!(!controller.has_source());
        let ticket = controller.begin().expect("begins even before a source exists");
        assert_eq!(
            controller.next_event(&ticket),
            PreviewEvent::Stopped,
            "a preview with no source has nothing to stream",
        );
    }

    #[test]
    fn begin_admits_a_single_streamer_at_a_time() {
        let controller = controller();

        let _ticket = controller.begin().expect("first begin");

        assert!(
            controller.begin().is_none(),
            "a second begin while running must not admit a second streamer",
        );
    }

    #[test]
    fn a_stale_ticket_is_stopped_after_a_restart() {
        let controller = controller();
        let stale = controller.begin().expect("first begin");
        controller.stop();

        let fresh = controller.begin().expect("restart after stop");

        assert_eq!(
            controller.next_event(&stale),
            PreviewEvent::Stopped,
            "a streamer from before the restart must die, not double-pump frames",
        );
        assert!(matches!(
            controller.next_event(&fresh),
            PreviewEvent::Frame { .. }
        ));
    }

    #[test]
    fn release_with_a_stale_ticket_leaves_the_new_stream_running() {
        let controller = controller();
        let stale = controller.begin().expect("first begin");
        controller.stop();
        let fresh = controller.begin().expect("restart after stop");

        controller.release(&stale);
        assert!(
            controller.is_running(),
            "a dead streamer's teardown must not kill its successor",
        );

        controller.release(&fresh);
        assert!(!controller.is_running());
    }

    #[test]
    fn has_no_transport_state_without_a_source() {
        let controller = new_controller();

        assert_eq!(controller.transport_state(), None);
        assert_eq!(
            controller.transport(TransportCommand::Play),
            None,
            "there is no deck to drive until a source is selected",
        );
    }

    #[test]
    fn forwards_transport_commands_to_the_active_source() {
        let controller = controller();

        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Playing),
            "a selected source reports its live transport state",
        );
        assert_eq!(
            controller.transport(TransportCommand::Pause),
            Some(Ok(TransportState::Paused)),
            "a command returns the source's resulting state",
        );
        assert_eq!(controller.transport_state(), Some(TransportState::Paused));
    }

    #[test]
    fn surfaces_a_transport_rejection_instead_of_a_state() {
        // A source that streams but cannot drive a tape — the port's default
        // rejection (issue #32).
        struct TransportlessSource;
        impl DvSource for TransportlessSource {
            fn next_signal(&mut self) -> DvSignal {
                DvSignal::NoSignal
            }
        }
        let controller = new_controller();
        controller.set_source(Box::new(TransportlessSource));

        assert_eq!(
            controller.transport(TransportCommand::Play),
            Some(Err(TransportError::Unsupported)),
            "a command the mechanism never sees must surface as an error",
        );
        assert_eq!(
            controller.transport_state(),
            Some(TransportState::Stopped),
            "the readout stays on the source's reported state, not the press's assumption",
        );
    }

    #[test]
    fn stopping_the_transport_shows_no_signal_in_the_stream() {
        let controller = controller_with(source_of([200, 40, 40]));
        let ticket = controller.begin().expect("preview begins");
        assert_close(frame_pixel(controller.next_event(&ticket)), [200, 40, 40]);

        controller.transport(TransportCommand::Stop);

        assert_eq!(
            controller.next_event(&ticket),
            PreviewEvent::NoSignal,
            "a stopped deck feeds signal loss into the running preview",
        );
    }

    #[test]
    fn switches_the_stream_when_the_source_is_swapped() {
        let controller = controller_with(source_of([200, 40, 40]));
        let ticket = controller.begin().expect("preview begins");

        assert_close(frame_pixel(controller.next_event(&ticket)), [200, 40, 40]);

        // Selecting another source swaps it in without restarting the preview.
        controller.set_source(source_of([40, 200, 40]));

        assert_close(frame_pixel(controller.next_event(&ticket)), [40, 200, 40]);
    }

    #[test]
    fn clearing_the_source_stops_the_preview() {
        let controller = controller();
        let ticket = controller.begin().expect("preview begins");
        controller.next_event(&ticket);

        controller.clear_source();

        assert!(!controller.has_source());
        assert!(
            !controller.is_running(),
            "losing the source must stop the preview, not freeze it",
        );
        assert_eq!(controller.next_event(&ticket), PreviewEvent::Stopped);
    }

    #[test]
    fn stops_cleanly_and_can_be_restarted() {
        // A looping source, so the restarted preview has footage to stream again
        // after the first session consumed the single frame (a default source
        // would stop at end of tape — issue #36).
        let controller = controller_with(Box::new(MockDvSource::looping(
            synth::encode_frame(VideoStandard::Pal, [1, 2, 3]).as_bytes().to_vec(),
        )));
        let ticket = controller.begin().expect("preview begins");
        match controller.next_event(&ticket) {
            PreviewEvent::Frame { jpeg, .. } => {
                assert_eq!(&jpeg[0..2], &[0xFF, 0xD8], "frames are JPEG (SOI marker)");
            }
            other => panic!("expected a frame, got {other:?}"),
        }

        controller.stop();
        assert!(!controller.is_running());
        assert_eq!(
            controller.next_event(&ticket),
            PreviewEvent::Stopped,
            "stopping must tear the stream down cleanly",
        );

        let ticket = controller.begin().expect("preview restarts (UI stop/start)");
        assert!(matches!(
            controller.next_event(&ticket),
            PreviewEvent::Frame { .. }
        ));
    }

    #[test]
    fn passes_signal_loss_through_and_recovers() {
        let controller = controller_with(dropout_source());
        let ticket = controller.begin().expect("preview begins");

        assert_close(frame_pixel(controller.next_event(&ticket)), [200, 40, 40]);
        assert_eq!(controller.next_event(&ticket), PreviewEvent::NoSignal);
        assert_eq!(
            controller.next_event(&ticket),
            PreviewEvent::NoSignal,
            "signal loss keeps the preview running, it does not end the stream",
        );
        assert!(controller.is_running());
        assert_close(
            frame_pixel(controller.next_event(&ticket)),
            [40, 200, 40],
            // the stream recovers cleanly when the signal returns
        );
    }

    #[test]
    fn a_decoded_images_geometry_outranks_the_raw_frames_byte_length() {
        // A decoder can paint any geometry regardless of what the raw frame's
        // byte length would classify it as (e.g. it fell back to a default
        // standard on undecodable input); the *decoded image's* geometry is
        // what must declare the standard (NTSC here → NTSC pacing and label),
        // per `VideoStandard::of_image`'s doc.
        struct AlwaysNtscDecoder;
        impl crate::dv::DvDecoder for AlwaysNtscDecoder {
            fn decode(&self, _frame: &crate::dv::DvFrame) -> RgbImage {
                RgbImage::solid(720, 480, [10, 20, 30])
            }
        }
        struct OddLengthSource;
        impl crate::dv::DvSource for OddLengthSource {
            fn next_signal(&mut self) -> crate::dv::DvSignal {
                // A length that matches neither PAL's nor NTSC's raw frame
                // size, so `VideoStandard::of_frame` alone would misclassify.
                crate::dv::DvSignal::Frame(crate::dv::DvFrame::new(vec![0u8; 1000]))
            }
        }
        let controller =
            PreviewController::new(Box::new(AlwaysNtscDecoder), Box::new(MinimalDvAudioDecoder));
        controller.set_source(Box::new(OddLengthSource));
        let ticket = controller.begin().expect("preview begins");

        match controller.next_event(&ticket) {
            PreviewEvent::Frame { standard, .. } => {
                assert_eq!(standard, VideoStandard::Ntsc);
            }
            other => panic!("expected a frame, got {other:?}"),
        }
    }

    #[test]
    fn frames_report_their_video_standard() {
        let ntsc_clip = synth::clip(VideoStandard::Ntsc, &[[10, 20, 30]]);
        let controller = controller_with(Box::new(MockDvSource::from_bytes(ntsc_clip)));
        let ticket = controller.begin().expect("preview begins");

        match controller.next_event(&ticket) {
            PreviewEvent::Frame { jpeg, standard, .. } => {
                assert_eq!(standard, VideoStandard::Ntsc);
                let decoded = image::load_from_memory(&jpeg).expect("valid JPEG");
                assert_eq!(
                    (decoded.width(), decoded.height()),
                    (720, 480),
                    "an NTSC frame must render at NTSC geometry",
                );
            }
            other => panic!("expected a frame, got {other:?}"),
        }
    }

    #[test]
    fn each_frame_event_carries_the_frames_decoded_audio() {
        let tone = synth::SynthTone {
            freq_hz: 500,
            amplitude: 200,
        };
        let clip = synth::encode_frame_with_audio(VideoStandard::Pal, [10, 20, 30], tone)
            .as_bytes()
            .to_vec();
        let controller = controller_with(Box::new(MockDvSource::from_bytes(clip)));
        let ticket = controller.begin().expect("preview begins");

        match controller.next_event(&ticket) {
            PreviewEvent::Frame { audio, .. } => {
                assert_eq!(
                    audio,
                    render_tone(tone, VideoStandard::Pal.audio_samples_per_frame()),
                    "the frame event carries the audio decoded from the same DV frame",
                );
                assert!(!audio.is_silent(), "a toned frame carries audible audio");
            }
            other => panic!("expected a frame, got {other:?}"),
        }
    }

    #[test]
    fn the_stream_emits_each_frames_audio_right_after_its_video() {
        let tone = synth::SynthTone {
            freq_hz: 500,
            amplitude: 200,
        };
        let clip = synth::encode_frame_with_audio(VideoStandard::Pal, [10, 20, 30], tone)
            .as_bytes()
            .to_vec();
        // Looping: the loop is driven for more frames than the one-frame clip
        // holds, so the source must feed an endless stream rather than stopping
        // at end of tape (issue #36).
        let controller = controller_with(Box::new(MockDvSource::looping(clip)));
        let ticket = controller.begin().expect("preview begins");

        let messages = run_with_fake_clock(&controller, &ticket, 2);

        let expected_pcm =
            render_tone(tone, VideoStandard::Pal.audio_samples_per_frame()).to_le_bytes();
        let kinds: Vec<&StreamMessage> = messages.iter().map(|(_, m)| m).collect();
        let mut frames_with_audio = 0;
        for pair in kinds.windows(2) {
            if matches!(pair[0], StreamMessage::Frame(_)) {
                frames_with_audio += 1;
                assert_eq!(
                    pair[1],
                    &StreamMessage::Audio(expected_pcm.clone()),
                    "each frame's audio must ride directly after its video, same tick",
                );
            }
        }
        assert_eq!(frames_with_audio, 2, "both frames must ship their audio");
    }

    #[test]
    fn encodes_an_rgb_image_as_a_decodable_jpeg() {
        let frame = RgbImage::solid(16, 16, [200, 100, 50]);

        let jpeg = encode_jpeg(&frame);

        assert_eq!(
            &jpeg[0..2],
            &[0xFF, 0xD8],
            "JPEG must start with an SOI marker"
        );
        assert_eq!(
            &jpeg[jpeg.len() - 2..],
            &[0xFF, 0xD9],
            "JPEG must end with an EOI marker",
        );
        // Round-trip through an independent decoder to confirm it is real JPEG
        // of the right size.
        let decoded = image::load_from_memory(&jpeg)
            .expect("valid JPEG")
            .to_rgb8();
        assert_eq!(decoded.dimensions(), (16, 16));
    }

    #[test]
    fn status_serializes_with_the_shape_the_ui_reads() {
        let signal = PreviewStatus::signal(VideoStandard::Pal);
        assert_eq!(
            serde_json::to_value(&signal).expect("serializable"),
            serde_json::json!({"state": "signal", "width": 720, "height": 576, "standard": "PAL"}),
        );
        assert_eq!(
            serde_json::to_value(PreviewStatus::NoSignal).expect("serializable"),
            serde_json::json!({"state": "noSignal"}),
        );
        assert_eq!(
            serde_json::to_value(PreviewStatus::Stopped).expect("serializable"),
            serde_json::json!({"state": "stopped"}),
        );
    }

    /// Drives [`run_preview_stream`] against a fake clock: `sleep` advances
    /// simulated time instead of blocking, `emit` records each message with
    /// its simulated timestamp and stops the controller after `max_frames`.
    fn run_with_fake_clock(
        controller: &PreviewController,
        ticket: &PreviewTicket,
        max_frames: usize,
    ) -> Vec<(Duration, StreamMessage)> {
        let start = Instant::now();
        let clock = Cell::new(start);
        let messages: RefCell<Vec<(Duration, StreamMessage)>> = RefCell::new(Vec::new());
        let frames = Cell::new(0usize);

        run_preview_stream(
            controller,
            ticket,
            |message| {
                if matches!(message, StreamMessage::Frame(_)) {
                    frames.set(frames.get() + 1);
                }
                messages
                    .borrow_mut()
                    .push((clock.get().duration_since(start), message));
                if frames.get() >= max_frames {
                    controller.stop();
                }
                Ok(())
            },
            |duration| clock.set(clock.get() + duration),
            || clock.get(),
        );

        messages.into_inner()
    }

    fn frame_times(messages: &[(Duration, StreamMessage)]) -> Vec<Duration> {
        messages
            .iter()
            .filter(|(_, message)| matches!(message, StreamMessage::Frame(_)))
            .map(|(at, _)| *at)
            .collect()
    }

    #[test]
    fn streams_every_frame_on_the_full_rate_grid_without_drift() {
        let clip = synth::clip(VideoStandard::Pal, &[[200, 40, 40], [40, 200, 40]]);
        // Looping: 50 frames are paced from a two-frame clip, so the source must
        // supply a continuous stream (issue #36).
        let controller = controller_with(Box::new(MockDvSource::looping(clip)));
        let ticket = controller.begin().expect("preview begins");

        let messages = run_with_fake_clock(&controller, &ticket, 50);

        let times = frame_times(&messages);
        assert_eq!(times.len(), 50);
        for (n, at) in times.iter().enumerate() {
            assert_eq!(
                *at,
                VideoStandard::Pal.frame_interval() * n as u32,
                "frame {n} must land on the 25 fps grid — no progressive lag",
            );
        }
        assert_eq!(
            messages.first().map(|(_, m)| m.clone()),
            Some(StreamMessage::Status(PreviewStatus::signal(VideoStandard::Pal))),
            "the stream declares its geometry before the first frame",
        );
        assert_eq!(
            messages.last().map(|(_, m)| m.clone()),
            Some(StreamMessage::Status(PreviewStatus::Stopped)),
        );
    }

    #[test]
    fn paces_ntsc_frames_at_the_ntsc_rate() {
        let clip = synth::clip(VideoStandard::Ntsc, &[[200, 40, 40], [40, 200, 40]]);
        // Looping: 30 frames from a two-frame clip (issue #36).
        let controller = controller_with(Box::new(MockDvSource::looping(clip)));
        let ticket = controller.begin().expect("preview begins");

        let messages = run_with_fake_clock(&controller, &ticket, 30);

        let times = frame_times(&messages);
        assert_eq!(times.len(), 30);
        for (n, at) in times.iter().enumerate() {
            assert_eq!(
                *at,
                VideoStandard::Ntsc.frame_interval() * n as u32,
                "frame {n} must land on the 30000/1001 fps grid",
            );
        }
    }

    #[test]
    fn reports_signal_loss_and_recovery_as_status_transitions() {
        let controller = controller_with(dropout_source());
        let ticket = controller.begin().expect("preview begins");

        let messages = run_with_fake_clock(&controller, &ticket, 2);

        // The per-frame audio is asserted on its own (see the audio tests);
        // here we watch the video/status transition sequence, so drop it and
        // normalize frame bytes away.
        let sequence: Vec<StreamMessage> = messages
            .iter()
            .filter_map(|(_, message)| match message {
                StreamMessage::Audio(_) => None,
                StreamMessage::Frame(_) => Some(StreamMessage::Frame(Vec::new())),
                status => Some(status.clone()),
            })
            .collect();
        assert_eq!(
            sequence,
            vec![
                StreamMessage::Status(PreviewStatus::signal(VideoStandard::Pal)),
                StreamMessage::Frame(Vec::new()),
                // Two dropout slots collapse into one status change — the UI
                // is told about transitions, not re-told every tick.
                StreamMessage::Status(PreviewStatus::NoSignal),
                StreamMessage::Status(PreviewStatus::signal(VideoStandard::Pal)),
                StreamMessage::Frame(Vec::new()),
                StreamMessage::Status(PreviewStatus::Stopped),
            ],
        );

        // The dropout stretch still consumes real time: polling stays paced
        // at frame rate rather than spinning.
        let times = frame_times(&messages);
        assert_eq!(
            times[1] - times[0],
            VideoStandard::Pal.frame_interval() * 3,
            "one frame slot plus two dropout slots sit between the frames",
        );
    }

    fn sample_datetime() -> RecordedDatetime {
        RecordedDatetime {
            year: 2003,
            month: 7,
            day: 14,
            hour: 21,
            minute: 30,
            second: 0,
        }
    }

    /// A one-frame PAL clip carrying [`sample_datetime`]'s cassette metadata.
    fn datetime_clip() -> Vec<u8> {
        synth::encode_frame_with_datetime(
            VideoStandard::Pal,
            [1, 2, 3],
            synth::SynthTone::SILENT,
            sample_datetime(),
        )
        .as_bytes()
        .to_vec()
    }

    #[test]
    fn recorded_datetime_is_none_before_any_frame_carries_it() {
        let controller = controller();

        assert_eq!(controller.recorded_datetime(), None);
    }

    #[test]
    fn recorded_datetime_picks_up_the_first_frame_that_carries_valid_packs() {
        let controller = controller_with(Box::new(MockDvSource::from_bytes(datetime_clip())));
        let ticket = controller.begin().expect("preview begins");

        controller.next_event(&ticket);

        assert_eq!(controller.recorded_datetime(), Some(sample_datetime()));
    }

    #[test]
    fn recorded_datetime_survives_a_dropout_within_the_same_session() {
        let mut clip = datetime_clip();
        clip.extend_from_slice(synth::encode_dropout(VideoStandard::Pal).as_bytes());
        let controller = controller_with(Box::new(MockDvSource::from_bytes(clip)));
        let ticket = controller.begin().expect("preview begins");

        controller.next_event(&ticket); // the frame carrying the packs
        controller.next_event(&ticket); // the dropout

        assert_eq!(
            controller.recorded_datetime(),
            Some(sample_datetime()),
            "signal loss must not clear the last-seen recorded datetime",
        );
    }

    #[test]
    fn recorded_datetime_resets_when_a_new_preview_session_starts() {
        // Looping, so the restarted session re-decodes the datetime-carrying
        // frame (a default source would stop at end of tape after the first
        // session consumed it — issue #36).
        let controller = controller_with(Box::new(MockDvSource::looping(datetime_clip())));
        let ticket = controller.begin().expect("preview begins");
        controller.next_event(&ticket);
        assert_eq!(controller.recorded_datetime(), Some(sample_datetime()));

        controller.stop();
        let ticket = controller.begin().expect("preview restarts");

        assert_eq!(
            controller.recorded_datetime(),
            None,
            "a new preview session must not carry over the previous session's timestamp",
        );
        controller.next_event(&ticket);
        assert_eq!(controller.recorded_datetime(), Some(sample_datetime()));
    }

    #[test]
    fn recorded_datetime_resets_when_the_source_changes() {
        let controller = controller_with(Box::new(MockDvSource::from_bytes(datetime_clip())));
        let ticket = controller.begin().expect("preview begins");
        controller.next_event(&ticket);
        assert_eq!(controller.recorded_datetime(), Some(sample_datetime()));

        // A different source carrying no cassette metadata.
        controller.set_source(source_of([9, 9, 9]));

        assert_eq!(
            controller.recorded_datetime(),
            None,
            "switching sources must not carry over the old source's timestamp",
        );
    }

    #[test]
    fn a_closed_channel_releases_the_stream() {
        let controller = controller();
        let ticket = controller.begin().expect("preview begins");

        run_preview_stream(
            &controller,
            &ticket,
            |_| Err(ChannelClosed),
            |_| {},
            Instant::now,
        );

        assert!(
            !controller.is_running(),
            "a dead webview must release the stream so a new one can begin",
        );
        assert!(controller.begin().is_some(), "the preview can start again");
    }

    #[test]
    fn a_channel_that_closes_during_sustained_signal_loss_releases_the_stream() {
        // A clip too short for one frame: the source reports NoSignal on every
        // poll and never yields a frame ("no tape").
        let controller = controller_with(Box::new(MockDvSource::from_bytes(vec![0u8; 16])));
        let ticket = controller.begin().expect("preview begins");

        let clock = Cell::new(Instant::now());
        let emits = Cell::new(0usize);
        run_preview_stream(
            &controller,
            &ticket,
            |_message| {
                emits.set(emits.get() + 1);
                // The first emit is the initial NoSignal transition (webview
                // still alive); by the next one — the liveness heartbeat — the
                // webview has closed.
                if emits.get() >= 2 {
                    Err(ChannelClosed)
                } else {
                    Ok(())
                }
            },
            |delay| clock.set(clock.get() + delay),
            || clock.get(),
        );

        assert!(
            emits.get() >= 2,
            "sustained signal loss must keep probing the channel, not go silent after the first status",
        );
        assert!(
            !controller.is_running(),
            "a webview that closes during signal loss must release the stream, not leave it stuck running",
        );
    }

    /// Issue #27's acceptance criteria, agent-side: replays real DV through
    /// the wired seam (`FullDvDecoder`/`FullDvAudioDecoder`, exactly what
    /// `lib.rs` constructs) via `MockDvSource`, the same replay path a real
    /// adapter's raw frames would take.
    mod wired_dispatchers_replay_real_dv {
        use super::*;
        use crate::dv::audio::{FullDvAudioDecoder, AUDIO_CHANNELS};
        use crate::dv::decoder::FullDvDecoder;
        use crate::dv::PAL_FRAME_BYTES;

        const PAL_TONE_DV: &[u8] = include_bytes!("../../fixtures/reference-pal-tone1k-48k.dv");
        const PAL_TONE_PCM: &[u8] = include_bytes!("../../fixtures/reference-pal-tone1k-48k.pcm");

        fn wired_controller() -> PreviewController {
            PreviewController::new(Box::new(FullDvDecoder), Box::new(FullDvAudioDecoder))
        }

        fn mean_channel(rgb: &image::RgbImage, channel: usize) -> f64 {
            let (w, h) = rgb.dimensions();
            let sum: u64 = rgb.pixels().map(|p| p[channel] as u64).sum();
            sum as f64 / (w as u64 * h as u64) as f64
        }

        #[test]
        fn a_real_dv_fixture_replayed_through_mockdvsource_decodes_its_gray_video_and_1khz_audio() {
            // reference-pal-tone1k-48k.dv is ffmpeg's `color=gray` PAL fixture,
            // 4 frames, a 1 kHz 48 kHz tone (fixtures/generate-reference.sh).
            assert_eq!(PAL_TONE_DV.len(), 4 * PAL_FRAME_BYTES, "fixture must be exactly 4 PAL frames");
            let oracle: Vec<i16> = PAL_TONE_PCM[..1920 * AUDIO_CHANNELS * 2]
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();

            let controller = wired_controller();
            controller.set_source(Box::new(MockDvSource::from_bytes(PAL_TONE_DV.to_vec())));
            let ticket = controller.begin().expect("preview begins");

            for n in 0..4 {
                match controller.next_event(&ticket) {
                    PreviewEvent::Frame { jpeg, standard, audio } => {
                        assert_eq!(standard, VideoStandard::Pal, "frame {n}");
                        let rgb = image::load_from_memory(&jpeg).expect("valid JPEG").to_rgb8();
                        assert_eq!(rgb.dimensions(), (720, 576), "frame {n}");
                        for c in 0..3 {
                            let mean = mean_channel(&rgb, c);
                            assert!(
                                (mean - 128.0).abs() <= 20.0,
                                "frame {n} channel {c} mean {mean} too far from the fixture's gray",
                            );
                        }

                        assert!(!audio.is_silent(), "frame {n} must carry the fixture's audible tone");
                        if n == 0 {
                            assert_eq!(
                                audio.samples, oracle,
                                "frame 0's decoded audio must match ffmpeg's oracle PCM exactly",
                            );
                        }
                    }
                    other => panic!("frame {n}: expected a frame, got {other:?}"),
                }
            }
        }

        #[test]
        fn a_synthetic_mock_frame_through_the_same_wired_pair_still_yields_its_tone_and_color() {
            // The dispatcher pair must leave the mock's synthetic behavior
            // byte-identical: this is the same clip/assertions `controller()`
            // exercises elsewhere in this module, just via the app-wired pair.
            let tone = synth::SynthTone {
                freq_hz: 500,
                amplitude: 200,
            };
            let clip = synth::encode_frame_with_audio(VideoStandard::Pal, [200, 40, 40], tone)
                .as_bytes()
                .to_vec();
            let controller = wired_controller();
            controller.set_source(Box::new(MockDvSource::from_bytes(clip)));
            let ticket = controller.begin().expect("preview begins");

            match controller.next_event(&ticket) {
                PreviewEvent::Frame { jpeg, standard, audio } => {
                    assert_eq!(standard, VideoStandard::Pal);
                    assert_close(top_left_pixel(&jpeg), [200, 40, 40]);
                    assert_eq!(
                        audio,
                        crate::dv::audio::render_tone(tone, VideoStandard::Pal.audio_samples_per_frame()),
                        "the mock's synthetic tone must still render exactly, unchanged by dispatch",
                    );
                }
                other => panic!("expected a frame, got {other:?}"),
            }
        }
    }
}
