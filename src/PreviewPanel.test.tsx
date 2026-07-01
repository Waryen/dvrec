import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import PreviewPanel from "./PreviewPanel";

// Hoisted so the (hoisted) vi.mock factory below can reference them.
const { invokeMock, MockChannel } = vi.hoisted(() => {
  // A stand-in for Tauri's IPC Channel that lets tests push frames to the panel.
  class MockChannel {
    onmessage: (message: unknown) => void = () => {};
    static instances: MockChannel[] = [];
    constructor() {
      MockChannel.instances.push(this);
    }
  }
  return { invokeMock: vi.fn(), MockChannel };
});
const lastChannel = () =>
  MockChannel.instances[MockChannel.instances.length - 1];

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
  Channel: MockChannel,
}));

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

  it("starts preview: opens a frame channel and renders each frame it receives", async () => {
    render(<PreviewPanel />);

    fireEvent.click(screen.getByRole("button", { name: /start preview/i }));

    // start_preview is invoked with a channel the backend pushes frames to.
    expect(invokeMock).toHaveBeenCalledWith(
      "start_preview",
      expect.objectContaining({ onFrame: expect.any(MockChannel) }),
    );

    // A frame arriving on the channel becomes a blob URL on the <img>.
    act(() => {
      lastChannel().onmessage(new Uint8Array([0xff, 0xd8]).buffer);
    });

    const img = await screen.findByRole("img", { name: /live preview/i });
    expect(img).toHaveAttribute("src", "blob:mock-frame");
    expect(screen.queryByText("NO SIGNAL")).toBeNull();
  });

  it("stops preview: invokes stop_preview and returns to NO SIGNAL", async () => {
    render(<PreviewPanel />);
    fireEvent.click(screen.getByRole("button", { name: /start preview/i }));
    act(() => {
      lastChannel().onmessage(new Uint8Array([0xff, 0xd8]).buffer);
    });
    await screen.findByRole("img", { name: /live preview/i });

    fireEvent.click(screen.getByRole("button", { name: /stop preview/i }));

    expect(await screen.findByText("NO SIGNAL")).toBeInTheDocument();
    expect(screen.queryByRole("img", { name: /live preview/i })).toBeNull();
    expect(invokeMock).toHaveBeenCalledWith("stop_preview");
  });
});
