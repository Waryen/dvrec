import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";

/// Record to MP4 (issue #8): pick a destination folder and a file name, then
/// start/stop encoding the captured stream to `<folder>/<name>.mp4`. Start opens
/// a status `Channel`; the recording only actually flips to REC when the backend
/// reports `recording`, and a `stopped`/`error` event (own Stop or backend-side
/// teardown, e.g. the preview stream ending) returns the panel to idle. On mount
/// it reads `recording_state` so it opens in sync with an already-running record.
///
/// The backend snapshot (`recording_state`) is the authority on liveness, not
/// the panel's local flag: on a failed Stop we re-sync from it (the backend may
/// have already finalized, so its Stop rejects), and while REC we poll it, so a
/// dead or absent status channel — e.g. a panel remounted mid-recording, which
/// has no channel — can never leave the pill stuck on REC.

type RecordingStatusEvent =
  | { state: "recording"; path: string }
  | { state: "stopped"; path: string }
  | { state: "error"; message: string };

interface RecordingSnapshot {
  state: "idle" | "recording";
  path: string | null;
}

function RecordPanel() {
  const [destinationFolder, setDestinationFolder] = useState("");
  const [fileName, setFileName] = useState("");
  const [format, setFormat] = useState("mp4");
  const [recording, setRecording] = useState(false);
  const [savedPath, setSavedPath] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Identifies the current recording session. The backend binds each
  // start_recording to its own status channel that can emit a trailing event
  // after a stop; handlers capture the session they were opened for and ignore
  // messages once it is superseded, so a stale channel can't reopen the UI.
  const sessionRef = useRef(0);

  useEffect(() => {
    invoke<RecordingSnapshot>("recording_state")
      .then((snapshot) => setRecording(snapshot.state === "recording"))
      .catch((e) => setError(String(e)));
  }, []);

  // While recording, poll the authoritative snapshot on a modest interval, so a
  // dead/absent status channel (e.g. a panel remounted mid-recording) can't
  // leave the pill stuck on REC: discovering the backend idle returns to READY.
  // No saved-path is claimed here — a poll that finds idle knows no path.
  useEffect(() => {
    if (!recording) return;
    const id = setInterval(() => {
      invoke<RecordingSnapshot>("recording_state")
        .then((snapshot) => {
          if (snapshot.state !== "recording") setRecording(false);
        })
        .catch(() => {});
    }, 2000);
    return () => clearInterval(id);
  }, [recording]);

  function handleStatus(event: RecordingStatusEvent) {
    switch (event.state) {
      case "recording":
        // The recording actually began.
        setRecording(true);
        setError(null);
        break;
      case "stopped":
        // Finalized without the user pressing Stop (backend-side teardown).
        setRecording(false);
        setSavedPath(event.path);
        break;
      case "error":
        setRecording(false);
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
    try {
      const { path } = await invoke<{ path: string }>("stop_recording");
      setRecording(false);
      setSavedPath(path);
      setError(null);
    } catch (e) {
      // Stop can reject because the backend already finalized (teardown raced
      // ahead of our click) — the local flag is not authoritative. Re-sync from
      // the snapshot: if it is idle, transition out of REC instead of staying
      // stuck; only surface the error if the backend still thinks it is
      // recording.
      try {
        const snapshot = await invoke<RecordingSnapshot>("recording_state");
        if (snapshot.state === "recording") {
          setError(String(e));
        } else {
          setRecording(false);
        }
      } catch {
        setError(String(e));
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
              disabled={recording}
            >
              Browse
            </button>
          </div>
        </label>
        <label className="output-field">
          <span className="output-label">File name</span>
          <div className="output-filename">
            <input
              className="output-filename-input"
              type="text"
              value={fileName}
              onChange={(e) => setFileName(e.target.value)}
              placeholder="recording"
              disabled={recording}
              aria-label="File name"
            />
            <span className="output-suffix">.mp4</span>
          </div>
        </label>
        <label className="output-field">
          <span className="output-label">Format</span>
          <select
            className="output-format"
            value={format}
            onChange={(e) => setFormat(e.target.value)}
            disabled={recording}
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
      <div className="recording-pane">
        <header className="recording-header">
          <span className="recording-title">RECORDING</span>
          {recording ? (
            <span className="recording-pill recording-pill-live">
              <span className="recording-dot" aria-hidden="true" />
              REC
            </span>
          ) : (
            <span className="recording-pill">READY</span>
          )}
        </header>
        {recording ? (
          <button
            type="button"
            className="recording-action recording-stop"
            onClick={stopRecording}
          >
            ■ Stop
          </button>
        ) : (
          <button
            type="button"
            className="recording-action recording-start"
            onClick={startRecording}
            disabled={!canStart}
          >
            ● Start recording
          </button>
        )}
        {savedPath && !recording && (
          <p className="recording-saved">Saved as {savedPath}</p>
        )}
        {error && <p className="recording-error">{error}</p>}
      </div>
    </section>
  );
}

export default RecordPanel;
