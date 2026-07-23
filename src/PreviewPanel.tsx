import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import {
  audioPlaybackSupported,
  AudioLevels,
  peakLevels,
  PreviewAudioPlayer,
  SILENT_LEVELS,
} from "./previewAudio";
import { formatRecordedDatetime, useRecordedDatetime } from "./cassetteMetadata";
import { TransportState } from "./transportState";

/// Preview transport (ADR-0005 video, ADR-0007 audio): the backend pushes JPEG
/// frames over an IPC `Channel` (the webview turns each into a blob URL for the
/// `<img>`) and, alongside each frame, one frame's worth of interleaved-stereo
/// PCM over a second channel — the webview plays it and reads L/R peak levels
/// off it, reported to the control bar's meters via `onLevelsChange`. A third
/// channel carries status transitions — the stream's geometry/standard, signal
/// loss (no tape, stopped deck, dropout), and teardown — so the panel renders
/// signal loss as a state instead of freezing on a stale frame.
///
/// The overlay's status pill mirrors the mockup's `ovStatus` (Playing/Paused/
/// Fast forward/Rewind/Stopped): TransportPanel is the authority on transport
/// state and owns sending commands, but this panel polls the same
/// `transport_state` read-only — like it already does for `cassette_metadata`
/// — so the overlay reflects the deck without depending on TransportPanel.

const OVERLAY_STATUS_LABEL: Record<TransportState, string> = {
  playing: "Playing",
  paused: "Paused",
  fastForwarding: "Fast forward",
  rewinding: "Rewind",
  stopped: "Stopped",
};

interface PreviewFormat {
  width: number;
  height: number;
  standard: string;
}

type PreviewStatus =
  | ({ state: "signal" } & PreviewFormat)
  | { state: "noSignal" }
  | { state: "stopped" };

interface PreviewPanelProps {
  /** Reports the current L/R peak levels so the control bar's meters can
   *  render them — the meters live outside this panel in the mockup's
   *  combined control bar, but the audio channel/player stay owned here
   *  alongside the frame and status channels they're opened with. */
  onLevelsChange?: (levels: AudioLevels) => void;
}

function PreviewPanel({ onLevelsChange }: PreviewPanelProps) {
  const [streaming, setStreaming] = useState(false);
  const [frameUrl, setFrameUrl] = useState<string | null>(null);
  const [format, setFormat] = useState<PreviewFormat | null>(null);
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
  // Read inside channel callbacks without retriggering effects on every parent
  // render (the prop is typically a fresh setState reference each render).
  const onLevelsChangeRef = useRef(onLevelsChange);
  onLevelsChangeRef.current = onLevelsChange;

  const recordedDatetime = useRecordedDatetime();

  // Read-only poll of the deck's transport state for the overlay's status
  // pill — TransportPanel is the authority that sends commands; this is the
  // same 1s poll cadence it uses to stay in sync with backend-driven changes.
  const [transportState, setTransportState] = useState<TransportState | null>(
    null,
  );
  useEffect(() => {
    const poll = () => {
      invoke<TransportState | null>("transport_state")
        .then(setTransportState)
        .catch(() => {});
    };
    poll();
    const id = setInterval(poll, 1000);
    return () => clearInterval(id);
  }, []);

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
    onLevelsChangeRef.current?.(peakLevels(new Int16Array(bytes)));
  }

  // The signal is paused or gone: stop scheduling and let the meters fall.
  function silenceAudio() {
    playerRef.current?.reset();
    onLevelsChangeRef.current?.(SILENT_LEVELS);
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
        {/* DV displays at 4:3 for both PAL (720 × 576) and NTSC (720 × 480):
            storage pixels are non-square, so this inner frame fixes the
            *display* aspect and is centered in the surface — the stream
            must not stretch to fill the surface's own (window-dependent)
            width. */}
        <div className="preview-frame">
          {frameUrl ? (
            <>
              <img
                className="preview-stream"
                src={frameUrl}
                alt="Live preview"
              />
              <div className="preview-overlay-status">
                <span className="preview-overlay-dot" aria-hidden="true" />
                <span>
                  {transportState
                    ? OVERLAY_STATUS_LABEL[transportState]
                    : "Streaming"}
                </span>
              </div>
              <div className="preview-overlay-timecode">--:--:--:--</div>
              {recordedDatetime && (
                <div className="preview-overlay-date">
                  {formatRecordedDatetime(recordedDatetime)}
                </div>
              )}
            </>
          ) : (
            <span className="preview-no-signal">NO SIGNAL</span>
          )}
        </div>
      </div>
      <div className="preview-controls">
        <button
          type="button"
          className="preview-control-button"
          onClick={startPreview}
          disabled={streaming}
        >
          Start preview
        </button>
        <button
          type="button"
          className="preview-control-button"
          onClick={stopPreview}
          disabled={!streaming}
        >
          Stop preview
        </button>
        <button
          type="button"
          className="preview-control-button preview-mute"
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
