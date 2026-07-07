import { fireEvent, render, screen, waitFor } from "@testing-library/react";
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
});
