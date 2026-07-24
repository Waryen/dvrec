import { render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import App from "./App";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
  // The record panel opens a status Channel; the shell tests never push events.
  Channel: class {
    onmessage: (message: unknown) => void = () => {};
  },
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));

describe("App shell", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    // The shell hosts panels with their own IPC traffic; answer each command
    // with its own shape.
    invokeMock.mockImplementation((command: unknown) => {
      switch (command) {
        case "get_app_info":
          return Promise.resolve({ name: "dvrec", version: "0.1.0" });
        case "transport_state":
          return Promise.resolve("stopped");
        case "recording_state":
          return Promise.resolve({ state: "idle", path: null, recordedMs: 0 });
        case "cassette_metadata":
          return Promise.resolve(null);
        default:
          return Promise.resolve({ sources: [], activeId: null });
      }
    });
  });

  it("hosts the source, cassette, preview, transport and record panels", async () => {
    render(<App />);
    expect(await screen.findByText("SOURCE")).toBeInTheDocument();
    expect(screen.getByText("CASSETTE")).toBeInTheDocument();
    expect(screen.getByText("LIVE PREVIEW")).toBeInTheDocument();
    expect(screen.getByText("TAPE POSITION")).toBeInTheDocument();
    expect(screen.getByText("OUTPUT")).toBeInTheDocument();
    expect(screen.getByText("RECORDING")).toBeInTheDocument();
  });

  it("renders an <h1>dvrec</h1> heading (webdriver/test/smoke.test.js finds it by By.css('h1'))", async () => {
    render(<App />);
    const heading = await screen.findByRole("heading", { level: 1 });
    expect(heading).toHaveTextContent("dvrec");
  });

  it("renders the app name and version returned from the backend", async () => {
    render(<App />);
    expect(await screen.findByText("dvrec v0.1.0")).toBeInTheDocument();
  });

  it("requests app info via the get_app_info IPC command", async () => {
    render(<App />);
    expect(await screen.findByText("dvrec v0.1.0")).toBeInTheDocument();
    expect(invokeMock).toHaveBeenCalledWith("get_app_info");
  });

  it("surfaces an error when the IPC command rejects", async () => {
    invokeMock.mockRejectedValue("boom");
    render(<App />);
    expect(
      await screen.findByText(/Failed to load app info: boom/),
    ).toBeInTheDocument();
  });
});
