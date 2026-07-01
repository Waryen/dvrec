import { useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";

/// Preview transport (ADR-0005): the backend pushes JPEG frames over an IPC
/// `Channel`; the webview turns each into a blob URL for the `<img>`. This
/// keeps raw pixels off the wire (only compact JPEGs cross) while remaining
/// live, which Tauri's single-body custom-scheme responder cannot do.

function PreviewPanel() {
  const [streaming, setStreaming] = useState(false);
  const [frameUrl, setFrameUrl] = useState<string | null>(null);

  function showFrame(bytes: ArrayBuffer) {
    const url = URL.createObjectURL(new Blob([bytes], { type: "image/jpeg" }));
    setFrameUrl((previous) => {
      if (previous) URL.revokeObjectURL(previous);
      return url;
    });
  }

  async function startPreview() {
    const onFrame = new Channel<ArrayBuffer>();
    onFrame.onmessage = showFrame;
    await invoke("start_preview", { onFrame });
    setStreaming(true);
  }

  async function stopPreview() {
    await invoke("stop_preview");
    setStreaming(false);
    setFrameUrl((previous) => {
      if (previous) URL.revokeObjectURL(previous);
      return null;
    });
  }

  return (
    <section className="preview-panel">
      <header className="preview-header">
        <span className="preview-title">LIVE PREVIEW</span>
        <span className="preview-format">DV stream · 720 × 576</span>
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
    </section>
  );
}

export default PreviewPanel;
