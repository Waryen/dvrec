import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AudioLevels, SILENT_LEVELS } from "./previewAudio";
import { TransportState } from "./transportState";

/// Camera transport controls (issue #7): drives the active source's tape deck
/// over AV/C. Rewind, a play/pause toggle, stop and fast-forward each issue a
/// transport command through the backend, which returns the resulting state;
/// the panel renders that state (active button + readout) and disables actions
/// that make no sense in it (rewind while rewinding, stop while stopped, and
/// everything until a source is selected). On mount it reads the current state
/// so it opens in sync with the deck.
///
/// The deck can also change without a click here: the Recording panel drives
/// the tape through the whole recording lifecycle — starting a recording rolls
/// it, pausing freezes it, resuming rolls it again, stopping halts it (issues
/// #9 and #33). So the backend state is the authority — a modest poll re-reads
/// it, so a deck the recording moved (or a source selected after mount) is
/// reflected here rather than showing a stale state.
///
/// The mockup's control bar also carries the stereo L/R audio meters — the
/// panel renders them from the `levels` prop the preview panel reports,
/// rather than owning any audio state itself.

type TransportCommand = "play" | "pause" | "stop" | "fastForward" | "rewind";

const STATE_LABEL: Record<TransportState, string> = {
  playing: "Playing",
  paused: "Paused",
  stopped: "Stopped",
  fastForwarding: "Fast-forwarding",
  rewinding: "Rewinding",
};

interface TransportPanelProps {
  /** Current L/R peak audio levels (0.0 – 1.0), reported by the preview panel. */
  levels?: AudioLevels;
}

function TransportPanel({ levels = SILENT_LEVELS }: TransportPanelProps) {
  // null until known: the deck reports no state until a source is selected.
  const [state, setState] = useState<TransportState | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    invoke<TransportState | null>("transport_state")
      .then(setState)
      .catch((e) => setError(String(e)));
  }, []);

  // Keep the readout in sync with backend-driven deck changes (a recording
  // pausing/resuming the tape, or a source selected after mount). A polling
  // failure is left silent so it never clobbers a real command error or the
  // rendered state.
  useEffect(() => {
    const id = setInterval(() => {
      invoke<TransportState | null>("transport_state")
        .then(setState)
        .catch(() => {});
    }, 1000);
    return () => clearInterval(id);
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
  const audioActive = levels.left > 0 || levels.right > 0;

  return (
    <section className="control-bar" aria-label="Tape transport">
      <div className="control-bar-position">
        <span className="control-bar-position-label">TAPE POSITION</span>
        <span className="control-bar-position-value" aria-live="polite">
          {hasSource ? STATE_LABEL[state] : "No source"}
        </span>
      </div>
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
      <div className="control-bar-meters">
        {(["left", "right"] as const).map((channel) => {
          const percent = Math.round(levels[channel] * 100);
          const label = channel === "left" ? "L" : "R";
          return (
            <div className="meter" key={channel}>
              {label === "L" && <span className="meter-label">L</span>}
              <div
                className="meter-track"
                role="meter"
                aria-label={`${label} audio level`}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={percent}
              >
                <div
                  className={
                    audioActive
                      ? "meter-fill meter-fill-active"
                      : "meter-fill meter-fill-idle"
                  }
                  style={audioActive ? { height: `${percent}%` } : undefined}
                />
              </div>
              {label === "R" && <span className="meter-label">R</span>}
            </div>
          );
        })}
      </div>
      {!hasSource && (
        <p className="transport-hint">Select a source to control its tape.</p>
      )}
      {error && <p className="transport-error">{error}</p>}
    </section>
  );
}

export default TransportPanel;
