import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import PreviewPanel from "./PreviewPanel";

// Hoisted so the (hoisted) vi.mock factory below can reference them.
const { invokeMock, MockChannel } = vi.hoisted(() => {
  // A stand-in for Tauri's IPC Channel that lets tests push messages to the panel.
  class MockChannel {
    onmessage: (message: unknown) => void = () => {};
    static instances: MockChannel[] = [];
    constructor() {
      MockChannel.instances.push(this);
    }
  }
  return { invokeMock: vi.fn(), MockChannel };
});
// startPreview creates the frame channel first, then the status channel.
const frameChannel = () =>
  MockChannel.instances[MockChannel.instances.length - 2];
const statusChannel = () =>
  MockChannel.instances[MockChannel.instances.length - 1];

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
  Channel: MockChannel,
}));

async function startStreaming() {
  fireEvent.click(screen.getByRole("button", { name: /start preview/i }));
  await screen.findByRole("button", { name: /stop preview/i });
}

function pushFrame() {
  act(() => {
    frameChannel().onmessage(new Uint8Array([0xff, 0xd8]).buffer);
  });
}

function pushStatus(status: unknown) {
  act(() => {
    statusChannel().onmessage(status);
  });
}

describe("Preview panel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockResolvedValue(undefined);
    MockChannel.instances = [];
    URL.createObjectURL = vi.fn(() => "blob:mock-frame");
    URL.revokeObjectURL = vi.fn();
  });

  it("shows the live-preview header and a NO SIGNAL surface before starting", () => {
    render(<PreviewPanel />);

    expect(screen.getByText("LIVE PREVIEW")).toBeInTheDocument();
    expect(screen.getByText("DV stream · 720 × 576")).toBeInTheDocument();
    expect(screen.getByText("NO SIGNAL")).toBeInTheDocument();
    expect(screen.queryByRole("img", { name: /live preview/i })).toBeNull();
  });

  it("starts preview: opens frame + status channels and renders received frames", async () => {
    render(<PreviewPanel />);

    await startStreaming();

    // start_preview is invoked with a frame channel and a status channel.
    expect(invokeMock).toHaveBeenCalledWith(
      "start_preview",
      expect.objectContaining({
        onFrame: expect.any(MockChannel),
        onStatus: expect.any(MockChannel),
      }),
    );

    // A frame arriving on the channel becomes a blob URL on the <img>.
    pushFrame();

    const img = await screen.findByRole("img", { name: /live preview/i });
    expect(img).toHaveAttribute("src", "blob:mock-frame");
    expect(screen.queryByText("NO SIGNAL")).toBeNull();
  });

  it("updates the format readout from the stream's signal status", async () => {
    render(<PreviewPanel />);
    await startStreaming();

    pushStatus({ state: "signal", width: 720, height: 480, standard: "NTSC" });

    expect(screen.getByText("DV stream · 720 × 480 · NTSC")).toBeInTheDocument();
  });

  it("drops the stale frame and shows NO SIGNAL on signal loss, still streaming", async () => {
    render(<PreviewPanel />);
    await startStreaming();
    pushFrame();
    await screen.findByRole("img", { name: /live preview/i });

    pushStatus({ state: "noSignal" });

    expect(screen.getByText("NO SIGNAL")).toBeInTheDocument();
    expect(
      screen.queryByRole("img", { name: /live preview/i }),
    ).toBeNull();
    expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:mock-frame");
    // The preview is still running — only the signal is gone.
    expect(screen.getByRole("button", { name: /stop preview/i })).toBeEnabled();
  });

  it("recovers from signal loss when frames arrive again", async () => {
    render(<PreviewPanel />);
    await startStreaming();
    pushFrame();
    await screen.findByRole("img", { name: /live preview/i });
    pushStatus({ state: "noSignal" });
    expect(screen.getByText("NO SIGNAL")).toBeInTheDocument();

    pushStatus({ state: "signal", width: 720, height: 576, standard: "PAL" });
    pushFrame();

    expect(
      await screen.findByRole("img", { name: /live preview/i }),
    ).toBeInTheDocument();
    expect(screen.queryByText("NO SIGNAL")).toBeNull();
  });

  it("resets the controls when the backend reports the stream stopped", async () => {
    render(<PreviewPanel />);
    await startStreaming();
    pushFrame();
    await screen.findByRole("img", { name: /live preview/i });

    // e.g. the active source vanished and a rescan cleared the preview.
    pushStatus({ state: "stopped" });

    expect(screen.getByRole("button", { name: /start preview/i })).toBeEnabled();
    expect(screen.getByRole("button", { name: /stop preview/i })).toBeDisabled();
    expect(screen.getByText("NO SIGNAL")).toBeInTheDocument();
  });

  it("stops preview: invokes stop_preview and returns to NO SIGNAL", async () => {
    render(<PreviewPanel />);
    await startStreaming();
    pushFrame();
    await screen.findByRole("img", { name: /live preview/i });

    fireEvent.click(screen.getByRole("button", { name: /stop preview/i }));

    expect(await screen.findByText("NO SIGNAL")).toBeInTheDocument();
    expect(screen.queryByRole("img", { name: /live preview/i })).toBeNull();
    expect(invokeMock).toHaveBeenCalledWith("stop_preview");
  });

  it("surfaces a start failure instead of pretending to stream", async () => {
    invokeMock.mockRejectedValueOnce(
      "no DV source selected — scan for sources and select one",
    );
    render(<PreviewPanel />);

    fireEvent.click(screen.getByRole("button", { name: /start preview/i }));

    expect(
      await screen.findByText(/no DV source selected/i),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /start preview/i })).toBeEnabled();
    expect(screen.getByRole("button", { name: /stop preview/i })).toBeDisabled();
  });

  it("ignores a late frame from a stopped session (no zombie frame, no leak)", async () => {
    render(<PreviewPanel />);
    await startStreaming();
    // Hold the stopped session's frame channel, then stop.
    const staleFrame = frameChannel();
    fireEvent.click(screen.getByRole("button", { name: /stop preview/i }));
    await screen.findByText("NO SIGNAL");

    // A frame the backend queued before it observed the stop arrives late.
    act(() => {
      staleFrame.onmessage(new Uint8Array([0xff, 0xd8]).buffer);
    });

    expect(screen.queryByRole("img", { name: /live preview/i })).toBeNull();
    expect(screen.getByText("NO SIGNAL")).toBeInTheDocument();
    // No blob was created for the ignored frame, so none leaks.
    expect(URL.createObjectURL).not.toHaveBeenCalled();
  });

  it("ignores a stale session's `stopped` so it can't tear down a fresh stream", async () => {
    render(<PreviewPanel />);
    await startStreaming();
    const staleStatus = statusChannel();

    // Stop, then start again — a new session with fresh channels.
    fireEvent.click(screen.getByRole("button", { name: /stop preview/i }));
    await screen.findByText("NO SIGNAL");
    await startStreaming();

    // The previous streamer, torn down, emits `stopped` on its old channel.
    act(() => {
      staleStatus.onmessage({ state: "stopped" });
    });

    // The fresh session stays live: a frame on the new channel still renders.
    pushFrame();
    expect(
      await screen.findByRole("img", { name: /live preview/i }),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /stop preview/i })).toBeEnabled();
  });

  it("revokes the active frame's blob URL on unmount", async () => {
    const { unmount } = render(<PreviewPanel />);
    await startStreaming();
    pushFrame();
    await screen.findByRole("img", { name: /live preview/i });

    unmount();

    expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:mock-frame");
  });
});
