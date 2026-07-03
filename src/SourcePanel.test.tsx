import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import SourcePanel from "./SourcePanel";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

const twoSources = {
  sources: [
    { id: "cam-1", name: "Sony DCR-TRV33E", detail: "AV/C Tape Recorder" },
    { id: "cam-2", name: "Mock DV source", detail: "Synthetic PAL fixture" },
  ],
  activeId: "cam-1",
};

const noSources = { sources: [], activeId: null };

describe("Source panel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("scans on mount and lists each detected source with its detail", async () => {
    invokeMock.mockResolvedValue(twoSources);

    render(<SourcePanel />);

    expect(invokeMock).toHaveBeenCalledWith("scan_dv_sources");
    expect(await screen.findByText("Sony DCR-TRV33E")).toBeInTheDocument();
    expect(screen.getByText("AV/C Tape Recorder")).toBeInTheDocument();
    expect(screen.getByText("Mock DV source")).toBeInTheDocument();
    expect(screen.getByText("Synthetic PAL fixture")).toBeInTheDocument();
  });

  it("shows an empty state when no source is detected", async () => {
    invokeMock.mockResolvedValue(noSources);

    render(<SourcePanel />);

    expect(await screen.findByText("No DV source detected")).toBeInTheDocument();
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("marks the active source as selected", async () => {
    invokeMock.mockResolvedValue(twoSources);

    render(<SourcePanel />);

    const active = await screen.findByRole("option", {
      name: /Sony DCR-TRV33E/,
    });
    expect(active).toHaveAttribute("aria-selected", "true");
    expect(
      screen.getByRole("option", { name: /Mock DV source/ }),
    ).toHaveAttribute("aria-selected", "false");
  });

  it("selects a source on click and marks it active from the backend's reply", async () => {
    invokeMock.mockResolvedValue(twoSources);
    render(<SourcePanel />);
    await screen.findByText("Sony DCR-TRV33E");

    invokeMock.mockResolvedValue({ ...twoSources, activeId: "cam-2" });
    fireEvent.click(screen.getByRole("option", { name: /Mock DV source/ }));

    expect(invokeMock).toHaveBeenCalledWith("select_dv_source", {
      id: "cam-2",
    });
    const selected = await screen.findByRole("option", {
      name: /Mock DV source/,
    });
    expect(selected).toHaveAttribute("aria-selected", "true");
    expect(
      screen.getByRole("option", { name: /Sony DCR-TRV33E/ }),
    ).toHaveAttribute("aria-selected", "false");
  });

  it("rescans on demand and renders the new detection result", async () => {
    invokeMock.mockResolvedValue(twoSources);
    render(<SourcePanel />);
    await screen.findByText("Sony DCR-TRV33E");

    // The Sony deck is unplugged between scans; the backend falls back to
    // the remaining source.
    invokeMock.mockResolvedValue({
      sources: [twoSources.sources[1]],
      activeId: "cam-2",
    });
    fireEvent.click(screen.getByRole("button", { name: /scan/i }));

    expect(await screen.findByRole("option", { name: /Mock DV source/ }))
      .toHaveAttribute("aria-selected", "true");
    expect(screen.queryByText("Sony DCR-TRV33E")).toBeNull();
  });

  it("surfaces a scan failure", async () => {
    invokeMock.mockRejectedValue("firewire bus fell over");

    render(<SourcePanel />);

    expect(
      await screen.findByText(/firewire bus fell over/),
    ).toBeInTheDocument();
  });
});
