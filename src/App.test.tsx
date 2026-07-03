import { render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import App from "./App";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

describe("App shell", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    // The shell hosts panels with their own IPC traffic; answer each command
    // with its own shape.
    invokeMock.mockImplementation((command: unknown) =>
      command === "get_app_info"
        ? Promise.resolve({ name: "dvrec", version: "0.1.0" })
        : Promise.resolve({ sources: [], activeId: null }),
    );
  });

  it("hosts the source panel next to the preview", async () => {
    render(<App />);
    expect(await screen.findByText("SOURCE")).toBeInTheDocument();
    expect(screen.getByText("LIVE PREVIEW")).toBeInTheDocument();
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
