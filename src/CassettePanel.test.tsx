import { act, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import CassettePanel, { formatRecordedDatetime } from "./CassettePanel";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

describe("formatRecordedDatetime", () => {
  it("formats the design's example", () => {
    expect(
      formatRecordedDatetime({
        year: 2003,
        month: 7,
        day: 14,
        hour: 21,
        minute: 30,
        second: 0,
      }),
    ).toBe("14 JUL 2003 · 21:30");
  });

  it("zero-pads a single-digit day and hour/minute", () => {
    expect(
      formatRecordedDatetime({
        year: 1999,
        month: 1,
        day: 5,
        hour: 9,
        minute: 5,
        second: 0,
      }),
    ).toBe("05 JAN 1999 · 09:05");
  });

  it("renders midnight as 00:00", () => {
    expect(
      formatRecordedDatetime({
        year: 2000,
        month: 12,
        day: 31,
        hour: 0,
        minute: 0,
        second: 59,
      }),
    ).toBe("31 DEC 2000 · 00:00");
  });
});

// The Recorded row is the only one backed by live poll data — Standard, Mode,
// and Tape length also render "Unavailable" (no backend source exists for
// them yet), so tests that care specifically about the Recorded value look up
// its row by the adjacent "Recorded" label rather than matching the text
// "Unavailable" directly, which would now be ambiguous.
function recordedValue() {
  return screen.getByText("Recorded").nextElementSibling;
}

describe("Cassette panel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("shows an unavailable state when no recorded date/time is known", async () => {
    invokeMock.mockResolvedValue(null);

    render(<CassettePanel />);

    expect(invokeMock).toHaveBeenCalledWith("cassette_metadata");
    await screen.findByText("Recorded");
    expect(recordedValue()).toHaveTextContent("Unavailable");
  });

  it("shows the formatted recorded date/time once known", async () => {
    invokeMock.mockResolvedValue({
      year: 2003,
      month: 7,
      day: 14,
      hour: 21,
      minute: 30,
      second: 0,
    });

    render(<CassettePanel />);

    expect(await screen.findByText("14 JUL 2003 · 21:30")).toBeInTheDocument();
  });

  it("shows Standard, Mode, and Tape length as unavailable (no backend source yet)", async () => {
    invokeMock.mockResolvedValue(null);

    render(<CassettePanel />);

    expect(screen.getByText("Standard").nextElementSibling).toHaveTextContent(
      "Unavailable",
    );
    expect(screen.getByText("Mode").nextElementSibling).toHaveTextContent(
      "Unavailable",
    );
    expect(
      screen.getByText("Tape length").nextElementSibling,
    ).toHaveTextContent("Unavailable");
  });

  it("includes the design's explanatory note", async () => {
    invokeMock.mockResolvedValue(null);

    render(<CassettePanel />);

    expect(
      await screen.findByText(
        "Recording date & time are read from the stream and embedded into the MP4.",
      ),
    ).toBeInTheDocument();
  });

  it("picks up a value that appears on a later poll", async () => {
    vi.useFakeTimers();
    try {
      let value: unknown = null;
      invokeMock.mockImplementation(() => Promise.resolve(value));

      render(<CassettePanel />);
      await act(async () => {}); // flush the mount read
      expect(recordedValue()).toHaveTextContent("Unavailable");

      value = {
        year: 2003,
        month: 7,
        day: 14,
        hour: 21,
        minute: 30,
        second: 0,
      };
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1000);
      });

      expect(screen.getByText("14 JUL 2003 · 21:30")).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("returns to unavailable after the backend resets on a new session", async () => {
    vi.useFakeTimers();
    try {
      let value: unknown = {
        year: 2003,
        month: 7,
        day: 14,
        hour: 21,
        minute: 30,
        second: 0,
      };
      invokeMock.mockImplementation(() => Promise.resolve(value));

      render(<CassettePanel />);
      await act(async () => {});
      expect(screen.getByText("14 JUL 2003 · 21:30")).toBeInTheDocument();

      value = null;
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1000);
      });

      expect(recordedValue()).toHaveTextContent("Unavailable");
    } finally {
      vi.useRealTimers();
    }
  });

  it("stops polling once unmounted", async () => {
    vi.useFakeTimers();
    try {
      invokeMock.mockResolvedValue(null);
      const { unmount } = render(<CassettePanel />);
      await act(async () => {});
      const callsBeforeUnmount = invokeMock.mock.calls.length;

      unmount();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5000);
      });

      expect(invokeMock.mock.calls.length).toBe(callsBeforeUnmount);
    } finally {
      vi.useRealTimers();
    }
  });

  it("treats an invoke rejection as unavailable without crashing", async () => {
    invokeMock.mockRejectedValue("cassette metadata not ready");

    render(<CassettePanel />);

    await screen.findByText("Recorded");
    expect(recordedValue()).toHaveTextContent("Unavailable");
  });

  it("ignores a stale slow response that resolves after a newer poll", async () => {
    vi.useFakeTimers();
    try {
      // The mount-time read stalls; the first interval poll answers with a
      // real value; then the stalled read finally resolves null. The panel
      // must keep the newer value — a stale response may not overwrite it.
      let resolveStale: (value: unknown) => void = () => {};
      const detected = {
        year: 2003,
        month: 7,
        day: 14,
        hour: 21,
        minute: 30,
        second: 0,
      };
      invokeMock
        .mockImplementationOnce(
          () => new Promise((resolve) => (resolveStale = resolve)),
        )
        .mockResolvedValue(detected);

      render(<CassettePanel />);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1000); // interval poll delivers `detected`
      });
      expect(screen.getByText("14 JUL 2003 · 21:30")).toBeInTheDocument();

      await act(async () => {
        resolveStale(null); // the stalled mount read answers late
      });

      expect(screen.getByText("14 JUL 2003 · 21:30")).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });
});
