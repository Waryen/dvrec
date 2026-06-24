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
    invokeMock.mockResolvedValue({ name: "dvrec", version: "0.1.0" });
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
