import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import TransportPanel from "./TransportPanel";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

describe("Transport panel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("reads the current transport state on mount and reflects it", async () => {
    invokeMock.mockResolvedValue("playing");

    render(<TransportPanel />);

    expect(invokeMock).toHaveBeenCalledWith("transport_state");
    expect(await screen.findByText("Playing")).toBeInTheDocument();
    // Playing → the primary button offers Pause.
    expect(screen.getByRole("button", { name: "Pause" })).toBeInTheDocument();
  });

  it("issues each transport command through the backend", async () => {
    invokeMock.mockResolvedValue("stopped");
    render(<TransportPanel />);
    await screen.findByText("Stopped");

    // Click each control, awaiting the state it settles into before the next,
    // then assert the command that flowed to the backend.
    const steps = [
      { name: "Play", resolved: "playing", command: "play", label: "Playing" },
      { name: "Pause", resolved: "paused", command: "pause", label: "Paused" },
      {
        name: "Rewind",
        resolved: "rewinding",
        command: "rewind",
        label: "Rewinding",
      },
      {
        name: "Fast-forward",
        resolved: "fastForwarding",
        command: "fastForward",
        label: "Fast-forwarding",
      },
      { name: "Stop", resolved: "stopped", command: "stop", label: "Stopped" },
    ] as const;

    for (const step of steps) {
      invokeMock.mockResolvedValue(step.resolved);
      fireEvent.click(screen.getByRole("button", { name: step.name }));
      expect(invokeMock).toHaveBeenCalledWith("transport_command", {
        command: step.command,
      });
      expect(await screen.findByText(step.label)).toBeInTheDocument();
    }
  });

  it("reflects the returned state and marks the active control", async () => {
    invokeMock.mockResolvedValue("playing");
    render(<TransportPanel />);
    await screen.findByText("Playing");

    invokeMock.mockResolvedValue("fastForwarding");
    fireEvent.click(screen.getByRole("button", { name: "Fast-forward" }));

    expect(await screen.findByText("Fast-forwarding")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Fast-forward" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });

  it("disables the action that matches the current state", async () => {
    invokeMock.mockResolvedValue("stopped");
    render(<TransportPanel />);
    await screen.findByText("Stopped");

    // Stopping again is nonsensical while already stopped.
    expect(screen.getByRole("button", { name: "Stop" })).toBeDisabled();
    // …but the deck can always be played.
    expect(screen.getByRole("button", { name: "Play" })).toBeEnabled();

    invokeMock.mockResolvedValue("rewinding");
    fireEvent.click(screen.getByRole("button", { name: "Rewind" }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Rewind" })).toBeDisabled(),
    );
  });

  it("disables every control and hints when no source is selected", async () => {
    invokeMock.mockResolvedValue(null);

    render(<TransportPanel />);

    expect(
      await screen.findByText(/Select a source to control its tape/),
    ).toBeInTheDocument();
    for (const name of ["Rewind", "Play", "Stop", "Fast-forward"]) {
      expect(screen.getByRole("button", { name })).toBeDisabled();
    }
  });

  it("surfaces a command failure", async () => {
    invokeMock.mockResolvedValue("playing");
    render(<TransportPanel />);
    await screen.findByText("Playing");

    invokeMock.mockRejectedValue("no DV source selected");
    fireEvent.click(screen.getByRole("button", { name: "Pause" }));

    expect(
      await screen.findByText(/no DV source selected/),
    ).toBeInTheDocument();
  });

  it("keeps the readout on the deck's real state when the deck rejects a command", async () => {
    // Issue #32's symptom was the inverse: a command the tape never saw read
    // as "Playing". A rejection must leave the state untouched and explain.
    invokeMock.mockResolvedValue("stopped");
    render(<TransportPanel />);
    await screen.findByText("Stopped");

    invokeMock.mockRejectedValue(
      "the deck rejected the transport command: E_FAIL",
    );
    fireEvent.click(screen.getByRole("button", { name: "Play" }));

    expect(
      await screen.findByText(/the deck rejected the transport command/),
    ).toBeInTheDocument();
    expect(screen.getByText("Stopped")).toBeInTheDocument();
  });

  it("reflects a backend-driven deck change (e.g. a recording pausing the tape)", async () => {
    // The deck starts playing; then a recording pause freezes the tape on the
    // backend without any click here. The poll must pick that up and show it.
    vi.useFakeTimers();
    try {
      let deckState: TransportStateValue = "playing";
      invokeMock.mockImplementation(() => Promise.resolve(deckState));

      render(<TransportPanel />);
      await act(async () => {}); // flush the mount read
      expect(screen.getByText("Playing")).toBeInTheDocument();

      // Recording pauses → the backend freezes the tape.
      deckState = "paused";
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1000);
      });

      expect(screen.getByText("Paused")).toBeInTheDocument();
      // Paused → the primary button offers Play again.
      expect(screen.getByRole("button", { name: "Play" })).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  describe("audio meters (control bar)", () => {
    // The preview panel owns the audio channel and reports levels up via a
    // callback; the control bar (this component) just renders whatever
    // levels prop it's given.
    it("renders silent meters by default", async () => {
      invokeMock.mockResolvedValue("stopped");
      render(<TransportPanel />);
      await screen.findByText("Stopped");

      expect(
        screen.getByRole("meter", { name: /L audio level/i }),
      ).toHaveAttribute("aria-valuenow", "0");
      expect(
        screen.getByRole("meter", { name: /R audio level/i }),
      ).toHaveAttribute("aria-valuenow", "0");
    });

    it("reflects the levels prop on the L/R meters", async () => {
      invokeMock.mockResolvedValue("playing");
      render(<TransportPanel levels={{ left: 0.5, right: 0.25 }} />);
      await screen.findByText("Playing");

      expect(
        screen.getByRole("meter", { name: /L audio level/i }),
      ).toHaveAttribute("aria-valuenow", "50");
      expect(
        screen.getByRole("meter", { name: /R audio level/i }),
      ).toHaveAttribute("aria-valuenow", "25");
    });

    it("falls back to idle-level meters when both channels are silent", async () => {
      invokeMock.mockResolvedValue("playing");
      render(<TransportPanel levels={{ left: 0, right: 0 }} />);
      await screen.findByText("Playing");

      expect(
        screen.getByRole("meter", { name: /L audio level/i }),
      ).toHaveAttribute("aria-valuenow", "0");
    });
  });
});

type TransportStateValue =
  | "playing"
  | "paused"
  | "stopped"
  | "fastForwarding"
  | "rewinding";
