import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";

/// Preview transport (ADR-0005): the backend pushes JPEG frames over an IPC
/// `Channel`; the webview turns each into a blob URL for the `<img>`. A second
/// channel carries status transitions — the stream's geometry/standard, signal
/// loss (no tape, stopped deck, dropout), and teardown — so the panel renders
/// signal loss as a state instead of freezing on a stale frame.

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
  const [error, setError] = useState<string | null>(null);
  // Mirrors frameUrl so unmount cleanup can revoke the last blob URL.
  const frameUrlRef = useRef<string | null>(null);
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
    },
    [],
  );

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
        // so the surface shows NO SIGNAL instead of a frozen image.
        clearFrame();
        break;
      case "stopped":
        // Backend-initiated teardown (e.g. the active source vanished).
        setStreaming(false);
        clearFrame();
        setFormat(null);
        break;
    }
  }

  async function startPreview() {
    const session = sessionRef.current + 1;
    sessionRef.current = session;
    const current = () => session === sessionRef.current;
    const onFrame = new Channel<ArrayBuffer>();
    onFrame.onmessage = (bytes) => {
      if (current()) showFrame(bytes);
    };
    const onStatus = new Channel<PreviewStatus>();
    onStatus.onmessage = (status) => {
      if (current()) handleStatus(status);
    };
    try {
      await invoke("start_preview", { onFrame, onStatus });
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
      <div className="preview-controls">
        <button type="button" onClick={startPreview} disabled={streaming}>
          Start preview
        </button>
        <button type="button" onClick={stopPreview} disabled={!streaming}>
          Stop preview
        </button>
      </div>
      {error && <p className="preview-error">{error}</p>}
    </section>
  );
}

export default PreviewPanel;
