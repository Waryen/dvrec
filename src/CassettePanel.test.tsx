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

describe("Cassette panel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("shows an unavailable state when no recorded date/time is known", async () => {
    invokeMock.mockResolvedValue(null);

    render(<CassettePanel />);

    expect(invokeMock).toHaveBeenCalledWith("cassette_metadata");
    expect(await screen.findByText("Unavailable")).toBeInTheDocument();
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
      expect(screen.getByText("Unavailable")).toBeInTheDocument();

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

      expect(screen.getByText("Unavailable")).toBeInTheDocument();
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

    expect(await screen.findByText("Unavailable")).toBeInTheDocument();
  });
});
