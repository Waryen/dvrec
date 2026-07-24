import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";

/// Record to MP4 (issue #8) with pause/resume (issue #9) and a live duration
/// counter (issue #10): pick a destination folder and a file name, then
/// start/stop/pause/resume encoding the captured stream to
/// `<folder>/<name>.mp4`. Start opens a status `Channel`; the panel only
/// actually flips to REC/PAUSED when the backend reports so, and a
/// `stopped`/`error` event (own Stop or backend-side teardown, e.g. the
/// preview stream ending) returns the panel to idle. On mount it reads
/// `recording_state` so it opens in sync with an already-running record.
///
/// The backend snapshot (`recording_state`) is the authority on liveness, not
/// the panel's local flag: on a failed Stop/Pause/Resume we re-sync from it
/// (the backend may have already finalized, so its call rejects), and while
/// active (recording or paused) we poll it on a tight interval, so a dead or
/// absent status channel — e.g. a panel remounted mid-recording, which has no
/// channel — can never leave the pill stuck on REC or PAUSED. That same poll
/// carries `recordedMs`, the actual recorded duration excluding paused time
/// (it is derived backend-side from the frame count, which does not advance
/// while paused — see `Recorder::recorded_duration`), which drives the
/// `HH:MM:SS` counter next to the pill.

type RecordingStatus = "idle" | "recording" | "paused";

/// Why a recording stopped (issue #36): the user asked for it (or a backend
/// teardown), versus the deck reaching the end of the tape and stopping itself.
/// Absent on older events / a plain stop, treated as `manual`.
type StopReason = "manual" | "endOfTape";

type RecordingStatusEvent =
  | { state: "recording"; path: string }
  | { state: "paused"; path: string }
  | { state: "stopped"; path: string; reason?: StopReason }
  | { state: "error"; message: string };

interface RecordingSnapshot {
  state: RecordingStatus;
  path: string | null;
  recordedMs: number;
}

/// Formats a recorded duration for the counter: milliseconds rounded down to
/// whole seconds, as `HH:MM:SS`. Hours are zero-padded to at least two digits
/// but grow beyond that for a recording past 99 hours, rather than wrapping.
export function formatDuration(ms: number): string {
  const totalSeconds = Math.floor(ms / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  const pad = (value: number) => value.toString().padStart(2, "0");
  return `${pad(hours)}:${pad(minutes)}:${pad(seconds)}`;
}

function RecordPanel() {
  const [destinationFolder, setDestinationFolder] = useState("");
  const [fileName, setFileName] = useState("");
  const [format, setFormat] = useState("mp4");
  const [status, setStatus] = useState<RecordingStatus>("idle");
  const [savedPath, setSavedPath] = useState<string | null>(null);
  // Whether the last saved recording ended because the deck reached the end of
  // the tape (issue #36), so the confirmation reads "Tape ended — recording
  // saved" instead of the plain "Saved as".
  const [endedAtTape, setEndedAtTape] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The recorded duration so far (issue #10), driven entirely by the backend
  // snapshot's `recordedMs` — never computed locally — so it inherits the
  // snapshot's pause/resume correctness for free.
  const [recordedMs, setRecordedMs] = useState(0);
  // Identifies the current recording session. The backend binds each
  // start_recording to its own status channel that can emit a trailing event
  // after a stop; handlers capture the session they were opened for and ignore
  // messages once it is superseded, so a stale channel can't reopen the UI.
  const sessionRef = useRef(0);

  const isActive = status !== "idle";

  // Applies a `recording_state` snapshot to the panel's status and duration
  // counter together, so every caller — mount, poll, and the pause/resume/stop
  // error-recovery re-syncs — keeps both in sync from one place. Every async
  // application of a snapshot must be guarded against a superseded session:
  // capture `sessionRef.current` when the request is dispatched and pass it
  // back here, so a response that resolves after a Stop/Start race (e.g. a
  // 500ms poll still in flight when the user stops and immediately starts a
  // new recording) is dropped rather than clobbering the new session's
  // status/counter with stale data.
  function applySnapshot(session: number, snapshot: RecordingSnapshot) {
    if (session !== sessionRef.current) return;
    setStatus(snapshot.state);
    setRecordedMs(snapshot.recordedMs);
  }

  useEffect(() => {
    const session = sessionRef.current;
    invoke<RecordingSnapshot>("recording_state")
      // So a panel remounted mid-recording shows the right elapsed time
      // immediately, not just after the first poll.
      .then((snapshot) => applySnapshot(session, snapshot))
      .catch((e) => setError(String(e)));
  }, []);

  // While active (recording or paused), poll the authoritative snapshot on a
  // tight interval, so a dead/absent status channel (e.g. a panel remounted
  // mid-recording) can't leave the pill stuck: discovering the backend idle
  // returns to READY, and a poll otherwise stays in sync with recording vs.
  // paused. The same poll drives the duration counter from `recordedMs` — 500ms
  // keeps the counter feeling live while still serving the re-sync role the
  // interval already had. No saved-path is claimed here — a poll that finds
  // idle knows no path.
  useEffect(() => {
    if (!isActive) return;
    const id = setInterval(() => {
      const session = sessionRef.current;
      invoke<RecordingSnapshot>("recording_state")
        .then((snapshot) => applySnapshot(session, snapshot))
        .catch(() => {});
    }, 500);
    return () => clearInterval(id);
  }, [isActive]);

  function handleStatus(event: RecordingStatusEvent) {
    switch (event.state) {
      case "recording":
        // The recording actually began, or a pause was resumed.
        setStatus("recording");
        setError(null);
        break;
      case "paused":
        setStatus("paused");
        setError(null);
        break;
      case "stopped":
        // Finalized without the user pressing Stop: a backend-side teardown, or
        // the deck reaching the end of the tape (issue #36). An `endOfTape`
        // reason switches the confirmation to "Tape ended — recording saved".
        setStatus("idle");
        setSavedPath(event.path);
        setEndedAtTape(event.reason === "endOfTape");
        break;
      case "error":
        setStatus("idle");
        setError(event.message);
        break;
    }
  }

  async function browse() {
    const chosen = await open({ directory: true });
    // A string is a chosen folder; null means the dialog was cancelled.
    if (typeof chosen === "string") setDestinationFolder(chosen);
  }

  async function startRecording() {
    const session = sessionRef.current + 1;
    sessionRef.current = session;
    const current = () => session === sessionRef.current;
    const onStatus = new Channel<RecordingStatusEvent>();
    onStatus.onmessage = (event) => {
      if (current()) handleStatus(event);
    };
    setSavedPath(null);
    setEndedAtTape(false);
    // A new recording starts at zero, regardless of what the previous
    // session's counter last showed.
    setRecordedMs(0);
    try {
      await invoke("start_recording", {
        destinationFolder,
        fileName,
        onStatus,
      });
      setError(null);
    } catch (e) {
      // Validation/permission/duplicate errors arrive as string rejections;
      // show them verbatim and stay idle.
      setError(String(e));
    }
  }

  async function stopRecording() {
    // Supersede the session first so any `stopped` the backend already queued on
    // the old channel is ignored; the resolved path is the confirmation's truth.
    sessionRef.current += 1;
    const session = sessionRef.current;
    try {
      const { path } = await invoke<{ path: string }>("stop_recording");
      setStatus("idle");
      setSavedPath(path);
      // The user pressed Stop, so this is a manual save, never an end-of-tape one.
      setEndedAtTape(false);
      setError(null);
    } catch (e) {
      // Stop can reject because the backend already finalized (teardown raced
      // ahead of our click) — the local flag is not authoritative. Re-sync from
      // the snapshot via applySnapshot (which re-syncs recordedMs too, and is
      // itself guarded against a session change while the re-sync was in
      // flight); only surface the error if the backend still thinks it is
      // active and this is still the current session.
      try {
        const snapshot = await invoke<RecordingSnapshot>("recording_state");
        applySnapshot(session, snapshot);
        if (snapshot.state !== "idle" && session === sessionRef.current) {
          setError(String(e));
        }
      } catch {
        setError(String(e));
      }
    }
  }

  async function pauseRecording() {
    const session = sessionRef.current;
    try {
      await invoke("pause_recording");
      setError(null);
      // The status channel's `paused` event is the authority for the pill.
    } catch (e) {
      setError(String(e));
      // Re-sync from the snapshot, mirroring stopRecording's robustness: the
      // backend may already have moved on (or rejected transiently) by the
      // time this settles. applySnapshot re-syncs recordedMs too and guards
      // against a superseded session.
      try {
        const snapshot = await invoke<RecordingSnapshot>("recording_state");
        applySnapshot(session, snapshot);
      } catch {
        // Leave status as-is; the error is already surfaced.
      }
    }
  }

  async function resumeRecording() {
    const session = sessionRef.current;
    try {
      await invoke("resume_recording");
      setError(null);
      // The status channel's `recording` event is the authority for the pill.
    } catch (e) {
      setError(String(e));
      try {
        const snapshot = await invoke<RecordingSnapshot>("recording_state");
        applySnapshot(session, snapshot);
      } catch {
        // Leave status as-is; the error is already surfaced.
      }
    }
  }

  const canStart =
    destinationFolder.trim() !== "" && fileName.trim() !== "";

  return (
    <section className="record-panel" aria-label="Recording">
      <div className="output-pane">
        <header className="output-header">
          <span className="output-title">OUTPUT</span>
        </header>
        <label className="output-field">
          <span className="output-label">Destination folder</span>
          <div className="output-folder">
            <input
              className="output-folder-input"
              type="text"
              readOnly
              value={destinationFolder}
              placeholder="No folder chosen"
              aria-label="Destination folder"
            />
            <button
              type="button"
              className="output-browse"
              onClick={browse}
              disabled={isActive}
            >
              Browse
            </button>
          </div>
        </label>
        <div className="output-fields-row">
          <label className="output-field output-field-filename">
            <span className="output-label">File name</span>
            <div className="output-filename">
              <input
                className="output-filename-input"
                type="text"
                value={fileName}
                onChange={(e) => setFileName(e.target.value)}
                placeholder="recording"
                disabled={isActive}
                aria-label="File name"
              />
              <span className="output-suffix">.mp4</span>
            </div>
          </label>
          <label className="output-field output-field-format">
            <span className="output-label">Format</span>
            <select
              className="output-format"
              value={format}
              onChange={(e) => setFormat(e.target.value)}
              disabled={isActive}
              aria-label="Format"
            >
              <option value="mp4">MP4 · H.264</option>
              <option value="avi" disabled>
                AVI — soon
              </option>
              <option value="mov" disabled>
                MOV — soon
              </option>
              <option value="mkv" disabled>
                MKV — soon
              </option>
            </select>
          </label>
        </div>
      </div>
      <div className="recording-pane">
        <header className="recording-header">
          <span className="recording-title">RECORDING</span>
          {status === "recording" && (
            <span className="recording-pill recording-pill-live">
              <span className="recording-dot" aria-hidden="true" />
              REC
            </span>
          )}
          {status === "paused" && (
            <span className="recording-pill recording-pill-paused">
              PAUSED
            </span>
          )}
          {status === "idle" && (
            <span className="recording-pill">READY</span>
          )}
        </header>
        <span className="recording-duration" aria-label="Recording duration">
          {formatDuration(recordedMs)}
        </span>
        {status === "idle" && (
          <button
            type="button"
            className="recording-action recording-start"
            onClick={startRecording}
            disabled={!canStart}
          >
            ● Start recording
          </button>
        )}
        {status === "recording" && (
          <div className="recording-controls">
            <button
              type="button"
              className="recording-action recording-pause"
              onClick={pauseRecording}
            >
              ❚❚ Pause
            </button>
            <button
              type="button"
              className="recording-action recording-stop"
              onClick={stopRecording}
            >
              ■ Stop
            </button>
          </div>
        )}
        {status === "paused" && (
          <div className="recording-controls">
            <button
              type="button"
              className="recording-action recording-resume"
              onClick={resumeRecording}
            >
              ● Resume
            </button>
            <button
              type="button"
              className="recording-action recording-stop"
              onClick={stopRecording}
            >
              ■ Stop
            </button>
          </div>
        )}
        {savedPath && status === "idle" && (
          <p className="recording-saved">
            {endedAtTape ? "Tape ended — recording saved: " : "Saved as "}
            {savedPath}
          </p>
        )}
        {error && <p className="recording-error">{error}</p>}
        {status === "idle" && !savedPath && !error && (
          <p className="recording-hint">
            Saved to your folder as MP4 with the recorded date embedded.
          </p>
        )}
      </div>
    </section>
  );
}

export default RecordPanel;
