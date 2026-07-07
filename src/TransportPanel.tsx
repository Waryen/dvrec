import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

/// Camera transport controls (issue #7): drives the active source's tape deck
/// over AV/C. Rewind, a play/pause toggle, stop and fast-forward each issue a
/// transport command through the backend, which returns the resulting state;
/// the panel renders that state (active button + readout) and disables actions
/// that make no sense in it (rewind while rewinding, stop while stopped, and
/// everything until a source is selected). On mount it reads the current state
/// so it opens in sync with the deck.

type TransportState =
  | "playing"
  | "paused"
  | "stopped"
  | "fastForwarding"
  | "rewinding";

type TransportCommand = "play" | "pause" | "stop" | "fastForward" | "rewind";

const STATE_LABEL: Record<TransportState, string> = {
  playing: "Playing",
  paused: "Paused",
  stopped: "Stopped",
  fastForwarding: "Fast-forwarding",
  rewinding: "Rewinding",
};

function TransportPanel() {
  // null until known: the deck reports no state until a source is selected.
  const [state, setState] = useState<TransportState | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    invoke<TransportState | null>("transport_state")
      .then(setState)
      .catch((e) => setError(String(e)));
  }, []);

  async function send(command: TransportCommand) {
    try {
      setState(await invoke<TransportState>("transport_command", { command }));
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  }

  const hasSource = state !== null;
  const playing = state === "playing";
  // The primary button is a single play/pause toggle, like the design's ▶/❚❚.
  const primaryCommand: TransportCommand = playing ? "pause" : "play";

  return (
    <section className="transport-panel" aria-label="Tape transport">
      <header className="transport-header">
        <span className="transport-title">TAPE POSITION</span>
        <span className="transport-state" aria-live="polite">
          {hasSource ? STATE_LABEL[state] : "No source"}
        </span>
      </header>
      <div className="transport-controls">
        <button
          type="button"
          className="transport-button"
          aria-label="Rewind"
          aria-pressed={state === "rewinding"}
          disabled={!hasSource || state === "rewinding"}
          onClick={() => send("rewind")}
        >
          ◀◀
        </button>
        <button
          type="button"
          className="transport-button transport-primary"
          aria-label={playing ? "Pause" : "Play"}
          aria-pressed={playing}
          disabled={!hasSource}
          onClick={() => send(primaryCommand)}
        >
          {playing ? "❚❚" : "▶"}
        </button>
        <button
          type="button"
          className="transport-button"
          aria-label="Stop"
          aria-pressed={state === "stopped"}
          disabled={!hasSource || state === "stopped"}
          onClick={() => send("stop")}
        >
          ■
        </button>
        <button
          type="button"
          className="transport-button"
          aria-label="Fast-forward"
          aria-pressed={state === "fastForwarding"}
          disabled={!hasSource || state === "fastForwarding"}
          onClick={() => send("fastForward")}
        >
          ▶▶
        </button>
      </div>
      {!hasSource && (
        <p className="transport-hint">Select a source to control its tape.</p>
      )}
      {error && <p className="transport-error">{error}</p>}
    </section>
  );
}

export default TransportPanel;
