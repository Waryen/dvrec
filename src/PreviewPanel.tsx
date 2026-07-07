import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import {
  audioPlaybackSupported,
  AudioLevels,
  peakLevels,
  PreviewAudioPlayer,
  SILENT_LEVELS,
} from "./previewAudio";

/// Preview transport (ADR-0005 video, ADR-0007 audio): the backend pushes JPEG
/// frames over an IPC `Channel` (the webview turns each into a blob URL for the
/// `<img>`) and, alongside each frame, one frame's worth of interleaved-stereo
/// PCM over a second channel — the webview plays it and reads L/R peak levels
/// off it for the meters. A third channel carries status transitions — the
/// stream's geometry/standard, signal loss (no tape, stopped deck, dropout),
/// and teardown — so the panel renders signal loss as a state instead of
/// freezing on a stale frame.

interface PreviewFormat {
  width: number;
  height: number;
  standard: string;
}

type PreviewStatus =
  | ({ state: "signal" } & PreviewFormat)
  | { state: "noSignal" }
  | { state: "stopped" };

function PreviewPanel() {
  const [streaming, setStreaming] = useState(false);
  const [frameUrl, setFrameUrl] = useState<string | null>(null);
  const [format, setFormat] = useState<PreviewFormat | null>(null);
  const [levels, setLevels] = useState<AudioLevels>(SILENT_LEVELS);
  const [muted, setMuted] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Mirrors frameUrl so unmount cleanup can revoke the last blob URL.
  const frameUrlRef = useRef<string | null>(null);
  // One reused audio player (one AudioContext) for the panel's lifetime; null
  // where Web Audio is unavailable, in which case playback is off but the
  // meters, driven off the raw PCM, still work.
  const playerRef = useRef<PreviewAudioPlayer | null>(null);
  // Read inside async/channel callbacks to apply the current mute state.
  const mutedRef = useRef(false);
  // Identifies the current preview session. The backend binds each
  // start_preview to its own channels that outlive a stop, and a torn-down
  // streamer can still emit a trailing frame or `stopped` on its old channel.
  // Handlers capture the session they were opened for and ignore messages once
  // it is superseded, so a stale channel can't clear a live preview or freeze a
  // stopped one.
  const sessionRef = useRef(0);

  useEffect(() => {
    frameUrlRef.current = frameUrl;
  }, [frameUrl]);
  useEffect(
    () => () => {
      if (frameUrlRef.current) URL.revokeObjectURL(frameUrlRef.current);
      void playerRef.current?.close();
    },
    [],
  );

  /// Lazily build the shared audio player (after the first Start click, which
  /// is the user gesture browsers require to start audio). Returns null when
  /// Web Audio is unavailable.
  function ensurePlayer(): PreviewAudioPlayer | null {
    if (!playerRef.current && audioPlaybackSupported()) {
      const player = new PreviewAudioPlayer();
      player.setMuted(mutedRef.current);
      playerRef.current = player;
    }
    return playerRef.current;
  }

  function showFrame(bytes: ArrayBuffer) {
    const url = URL.createObjectURL(new Blob([bytes], { type: "image/jpeg" }));
    setFrameUrl((previous) => {
      if (previous) URL.revokeObjectURL(previous);
      return url;
    });
  }

  function clearFrame() {
    setFrameUrl((previous) => {
      if (previous) URL.revokeObjectURL(previous);
      return null;
    });
  }

  function playAudio(bytes: ArrayBuffer) {
    playerRef.current?.enqueue(bytes);
    setLevels(peakLevels(new Int16Array(bytes)));
  }

  // The signal is paused or gone: stop scheduling and let the meters fall.
  function silenceAudio() {
    playerRef.current?.reset();
    setLevels(SILENT_LEVELS);
  }

  function handleStatus(status: PreviewStatus) {
    switch (status.state) {
      case "signal":
        setFormat({
          width: status.width,
          height: status.height,
          standard: status.standard,
        });
        break;
      case "noSignal":
        // The signal is gone but the stream is still up: drop the stale frame
        // so the surface shows NO SIGNAL instead of a frozen image, and quiet
        // the audio so the meters don't hang on the last chunk.
        clearFrame();
        silenceAudio();
        break;
      case "stopped":
        // Backend-initiated teardown (e.g. the active source vanished).
        setStreaming(false);
        clearFrame();
        setFormat(null);
        silenceAudio();
        break;
    }
  }

  async function startPreview() {
    const session = sessionRef.current + 1;
    sessionRef.current = session;
    const current = () => session === sessionRef.current;
    const player = ensurePlayer();
    await player?.resume();
    const onFrame = new Channel<ArrayBuffer>();
    onFrame.onmessage = (bytes) => {
      if (current()) showFrame(bytes);
    };
    const onStatus = new Channel<PreviewStatus>();
    onStatus.onmessage = (status) => {
      if (current()) handleStatus(status);
    };
    const onAudio = new Channel<ArrayBuffer>();
    onAudio.onmessage = (bytes) => {
      if (current()) playAudio(bytes);
    };
    try {
      await invoke("start_preview", { onFrame, onAudio, onStatus });
    } catch (e) {
      setError(String(e));
      return;
    }
    setError(null);
    setStreaming(true);
  }

  async function stopPreview() {
    // Supersede the session first so any frame or `stopped` the backend already
    // queued on the old channels is ignored rather than left on screen.
    sessionRef.current += 1;
    await invoke("stop_preview");
    setStreaming(false);
    clearFrame();
    silenceAudio();
  }

  function toggleMute() {
    const next = !muted;
    setMuted(next);
    mutedRef.current = next;
    playerRef.current?.setMuted(next);
  }

  const formatLabel = format
    ? `DV stream · ${format.width} × ${format.height} · ${format.standard}`
    : "DV stream · 720 × 576";

  return (
    <section className="preview-panel">
      <header className="preview-header">
        <span className="preview-title">LIVE PREVIEW</span>
        <span className="preview-format">{formatLabel}</span>
      </header>
      <div className="preview-surface">
        {frameUrl ? (
          <img className="preview-stream" src={frameUrl} alt="Live preview" />
        ) : (
          <span className="preview-no-signal">NO SIGNAL</span>
        )}
      </div>
      <div className="preview-meters">
        {(["left", "right"] as const).map((channel) => {
          const percent = Math.round(levels[channel] * 100);
          const label = channel === "left" ? "L" : "R";
          return (
            <div className="preview-meter" key={channel}>
              <span className="preview-meter-label">{label}</span>
              <div
                className="preview-meter-track"
                role="meter"
                aria-label={`${label} audio level`}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={percent}
              >
                <div
                  className="preview-meter-fill"
                  style={{ width: `${percent}%` }}
                />
              </div>
            </div>
          );
        })}
      </div>
      <div className="preview-controls">
        <button type="button" onClick={startPreview} disabled={streaming}>
          Start preview
        </button>
        <button type="button" onClick={stopPreview} disabled={!streaming}>
          Stop preview
        </button>
        <button
          type="button"
          className="preview-mute"
          onClick={toggleMute}
          aria-pressed={muted}
        >
          {muted ? "Unmute" : "Mute"}
        </button>
      </div>
      {error && <p className="preview-error">{error}</p>}
    </section>
  );
}

export default PreviewPanel;
