import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import RecordPanel, { formatDuration } from "./RecordPanel";

// Hoisted so the (hoisted) vi.mock factories below can reference them.
const { invokeMock, openMock, MockChannel } = vi.hoisted(() => {
  // A stand-in for Tauri's IPC Channel that lets tests push status events.
  class MockChannel {
    onmessage: (message: unknown) => void = () => {};
    static instances: MockChannel[] = [];
    constructor() {
      MockChannel.instances.push(this);
    }
  }
  return { invokeMock: vi.fn(), openMock: vi.fn(), MockChannel };
});

// startRecording opens exactly one status channel per session.
const statusChannel = () =>
  MockChannel.instances[MockChannel.instances.length - 1];

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
  Channel: MockChannel,
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: (...args: unknown[]) => openMock(...args),
}));

const FOLDER = "/home/user/Videos";
const SAVED = "/home/user/Videos/holiday_tape.mp4";

function pushStatus(status: unknown) {
  act(() => {
    statusChannel().onmessage(status);
  });
}

async function chooseFolder(folder = FOLDER) {
  openMock.mockResolvedValue(folder);
  fireEvent.click(screen.getByRole("button", { name: /browse/i }));
  await screen.findByDisplayValue(folder);
}

function typeFileName(name = "holiday_tape") {
  fireEvent.change(screen.getByLabelText(/file name/i), {
    target: { value: name },
  });
}

// Fill both output fields and click Start, awaiting the start_recording call so
// its resolved promise flushes inside act().
async function startRecording(folder = FOLDER, name = "holiday_tape") {
  await chooseFolder(folder);
  typeFileName(name);
  fireEvent.click(screen.getByRole("button", { name: /start recording/i }));
  await waitFor(() =>
    expect(invokeMock).toHaveBeenCalledWith(
      "start_recording",
      expect.objectContaining({
        destinationFolder: folder,
        fileName: name,
        onStatus: expect.any(MockChannel),
      }),
    ),
  );
}

describe("Record panel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockImplementation((command: unknown) => {
      switch (command) {
        case "recording_state":
          return Promise.resolve({ state: "idle", path: null, recordedMs: 0 });
        case "stop_recording":
          return Promise.resolve({ path: SAVED });
        default:
          return Promise.resolve(undefined);
      }
    });
    openMock.mockReset();
    MockChannel.instances = [];
  });

  it("renders the output fields and a READY pill", async () => {
    render(<RecordPanel />);

    expect(await screen.findByText("OUTPUT")).toBeInTheDocument();
    // Destination folder starts empty with a Browse button.
    expect(screen.getByLabelText(/destination folder/i)).toHaveValue("");
    expect(screen.getByRole("button", { name: /browse/i })).toBeInTheDocument();
    // File name field and a fixed .mp4 suffix.
    expect(screen.getByLabelText(/file name/i)).toBeInTheDocument();
    expect(screen.getByText(".mp4")).toBeInTheDocument();
    // Format defaults to MP4; the other codecs are present but disabled.
    const format = screen.getByLabelText(/format/i);
    expect(format).toHaveValue("mp4");
    expect(screen.getByRole("option", { name: /MP4/i })).toBeEnabled();
    for (const codec of [/AVI/i, /MOV/i, /MKV/i]) {
      expect(screen.getByRole("option", { name: codec })).toBeDisabled();
    }
    // Idle status pill.
    expect(screen.getByText("READY")).toBeInTheDocument();
    expect(screen.queryByText("REC")).toBeNull();
  });

  it("opens a folder picker and shows the chosen folder; cancel leaves it unchanged", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /browse/i });

    openMock.mockResolvedValue(FOLDER);
    fireEvent.click(screen.getByRole("button", { name: /browse/i }));

    expect(openMock).toHaveBeenCalledWith({ directory: true });
    expect(await screen.findByDisplayValue(FOLDER)).toBeInTheDocument();

    // Cancelling the dialog (null) leaves the previous folder in place.
    openMock.mockResolvedValue(null);
    fireEvent.click(screen.getByRole("button", { name: /browse/i }));
    await waitFor(() => expect(openMock).toHaveBeenCalledTimes(2));
    expect(screen.getByDisplayValue(FOLDER)).toBeInTheDocument();
  });

  it("disables Start until a folder and a file name are both present", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });

    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeDisabled();

    await chooseFolder();
    // Folder alone is not enough.
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeDisabled();

    typeFileName();
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeEnabled();

    // Whitespace-only name does not count.
    typeFileName("   ");
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeDisabled();
  });

  it("starts recording and switches to the recording state on the recording event", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });

    await startRecording();

    // The recording only actually begins once the backend says so.
    pushStatus({ state: "recording", path: SAVED });

    expect(screen.getByText("REC")).toBeInTheDocument();
    expect(screen.queryByText("READY")).toBeNull();
    expect(screen.getByRole("button", { name: /stop/i })).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /start recording/i }),
    ).toBeNull();
    // Output fields are locked while recording.
    expect(screen.getByLabelText(/file name/i)).toBeDisabled();
    expect(screen.getByRole("button", { name: /browse/i })).toBeDisabled();
    expect(screen.getByLabelText(/format/i)).toBeDisabled();
  });

  it("stops recording and shows the saved confirmation", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });

    fireEvent.click(screen.getByRole("button", { name: /stop/i }));

    expect(invokeMock).toHaveBeenCalledWith("stop_recording");
    const saved = await screen.findByText(/saved as/i);
    expect(saved).toHaveTextContent(SAVED);
    expect(screen.getByText("READY")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeInTheDocument();
    expect(screen.getByLabelText(/file name/i)).toBeEnabled();
  });

  it("shows a start error and stays idle when start_recording rejects", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await chooseFolder();
    typeFileName();

    invokeMock.mockImplementation((command: unknown) =>
      command === "start_recording"
        ? Promise.reject("File already exists: holiday_tape.mp4")
        : Promise.resolve({ state: "idle", path: null, recordedMs: 0 }),
    );
    fireEvent.click(screen.getByRole("button", { name: /start recording/i }));

    expect(await screen.findByText(/File already exists/i)).toBeInTheDocument();
    // Verbatim error, still idle, fields re-enabled.
    expect(screen.getByText("READY")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeEnabled();
    expect(screen.getByLabelText(/file name/i)).toBeEnabled();
  });

  it("returns to idle and shows the message on an error status event", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });
    expect(screen.getByText("REC")).toBeInTheDocument();

    pushStatus({ state: "error", message: "capture stream stopped" });

    expect(
      await screen.findByText(/capture stream stopped/i),
    ).toBeInTheDocument();
    expect(screen.getByText("READY")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeEnabled();
  });

  it("returns to idle with a confirmation on a stopped event the user did not trigger", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });

    // Backend-side teardown (e.g. the preview stream stopped).
    pushStatus({ state: "stopped", path: SAVED });

    expect(screen.getByText("READY")).toBeInTheDocument();
    const saved = screen.getByText(/saved as/i);
    expect(saved).toHaveTextContent(SAVED);
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeInTheDocument();
  });

  it("shows a tape-ended confirmation when the deck stopped itself (end of tape)", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });

    // The deck reached the end of the tape and stopped itself (issue #36).
    pushStatus({ state: "stopped", path: SAVED, reason: "endOfTape" });

    expect(screen.getByText("READY")).toBeInTheDocument();
    const saved = screen.getByText(/tape ended/i);
    expect(saved).toHaveTextContent(SAVED);
    // It is a tape-ended message, not the plain manual "Saved as".
    expect(screen.queryByText(/saved as/i)).not.toBeInTheDocument();
  });

  it("syncs to the recording state from recording_state on mount", async () => {
    invokeMock.mockImplementation((command: unknown) =>
      command === "recording_state"
        ? Promise.resolve({ state: "recording", path: SAVED, recordedMs: 0 })
        : Promise.resolve(undefined),
    );

    render(<RecordPanel />);

    expect(await screen.findByText("REC")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /stop/i })).toBeInTheDocument();
  });

  it("ignores status events from a superseded session after stopping", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });

    // Hold the recording session's channel, then stop.
    const stale = statusChannel();
    fireEvent.click(screen.getByRole("button", { name: /stop/i }));
    await screen.findByText(/saved as/i);

    // A late event the backend queued before it observed the stop must not
    // reopen the recording UI or surface a stale error.
    act(() => {
      stale.onmessage({ state: "error", message: "should be ignored" });
    });

    expect(screen.queryByText(/should be ignored/i)).toBeNull();
    expect(screen.getByText("READY")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeInTheDocument();
  });

  it("re-syncs to idle when Stop rejects because the backend already finalized", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });
    expect(screen.getByText("REC")).toBeInTheDocument();

    // The backend tore down first, so its Stop rejects — but the authoritative
    // snapshot is idle, so the panel must leave REC, not stay stuck.
    invokeMock.mockImplementation((command: unknown) => {
      if (command === "stop_recording")
        return Promise.reject("no recording is in progress");
      if (command === "recording_state")
        return Promise.resolve({ state: "idle", path: null, recordedMs: 0 });
      return Promise.resolve(undefined);
    });
    fireEvent.click(screen.getByRole("button", { name: /stop/i }));

    expect(await screen.findByText("READY")).toBeInTheDocument();
    expect(screen.queryByText("REC")).toBeNull();
    expect(
      screen.queryByText(/no recording is in progress/i),
    ).toBeNull();
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeInTheDocument();
  });

  it("stays REC and surfaces the error when Stop rejects but the backend is still recording", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });

    invokeMock.mockImplementation((command: unknown) => {
      if (command === "stop_recording") return Promise.reject("transient failure");
      if (command === "recording_state")
        return Promise.resolve({ state: "recording", path: SAVED, recordedMs: 0 });
      return Promise.resolve(undefined);
    });
    fireEvent.click(screen.getByRole("button", { name: /stop/i }));

    expect(await screen.findByText(/transient failure/i)).toBeInTheDocument();
    expect(screen.getByText("REC")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /stop/i })).toBeInTheDocument();
  });

  it("pauses recording and shows the PAUSED pill with Resume and Stop", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });
    expect(screen.getByText("REC")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /pause/i }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("pause_recording"),
    );

    pushStatus({ state: "paused", path: SAVED });

    expect(screen.getByText("PAUSED")).toBeInTheDocument();
    expect(screen.queryByText("REC")).toBeNull();
    expect(screen.getByRole("button", { name: /resume/i })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /stop/i })).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /start recording/i }),
    ).toBeNull();
    // Output fields stay locked while paused.
    expect(screen.getByLabelText(/file name/i)).toBeDisabled();
    expect(screen.getByRole("button", { name: /browse/i })).toBeDisabled();
    expect(screen.getByLabelText(/format/i)).toBeDisabled();
  });

  it("resumes recording from PAUSED and returns to REC", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });
    fireEvent.click(screen.getByRole("button", { name: /pause/i }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("pause_recording"),
    );
    pushStatus({ state: "paused", path: SAVED });
    expect(screen.getByText("PAUSED")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /resume/i }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("resume_recording"),
    );

    pushStatus({ state: "recording", path: SAVED });

    expect(screen.getByText("REC")).toBeInTheDocument();
    expect(screen.queryByText("PAUSED")).toBeNull();
    expect(screen.getByRole("button", { name: /pause/i })).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /resume/i }),
    ).toBeNull();
  });

  it("stops recording from PAUSED and shows the saved confirmation", async () => {
    render(<RecordPanel />);
    await screen.findByRole("button", { name: /start recording/i });
    await startRecording();
    pushStatus({ state: "recording", path: SAVED });
    fireEvent.click(screen.getByRole("button", { name: /pause/i }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("pause_recording"),
    );
    pushStatus({ state: "paused", path: SAVED });
    expect(screen.getByText("PAUSED")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /stop/i }));

    expect(invokeMock).toHaveBeenCalledWith("stop_recording");
    const saved = await screen.findByText(/saved as/i);
    expect(saved).toHaveTextContent(SAVED);
    expect(screen.getByText("READY")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /start recording/i }),
    ).toBeInTheDocument();
    expect(screen.getByLabelText(/file name/i)).toBeEnabled();
  });

  it("syncs to the paused state from recording_state on mount", async () => {
    invokeMock.mockImplementation((command: unknown) =>
      command === "recording_state"
        ? Promise.resolve({ state: "paused", path: SAVED, recordedMs: 0 })
        : Promise.resolve(undefined),
    );

    render(<RecordPanel />);

    expect(await screen.findByText("PAUSED")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /resume/i })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /stop/i })).toBeInTheDocument();
  });

  it("polls recording_state while recording and returns to idle if the backend stopped without a channel", async () => {
    // A panel remounted mid-recording is REC (from the snapshot) but holds no
    // status channel, so only the poll can notice the backend has finalized.
    vi.useFakeTimers();
    try {
      let backendState: "recording" | "idle" = "recording";
      invokeMock.mockImplementation((command: unknown) =>
        command === "recording_state"
          ? Promise.resolve({
              state: backendState,
              path: backendState === "recording" ? SAVED : null,
              recordedMs: 0,
            })
          : Promise.resolve(undefined),
      );

      render(<RecordPanel />);
      // Flush the mount snapshot (a microtask, not a timer) → REC.
      await act(async () => {});
      expect(screen.getByText("REC")).toBeInTheDocument();

      // The backend finalizes; the next 500ms poll must discover idle.
      backendState = "idle";
      await act(async () => {
        await vi.advanceTimersByTimeAsync(500);
      });

      expect(screen.getByText("READY")).toBeInTheDocument();
      expect(screen.queryByText("REC")).toBeNull();
      // A poll that finds idle claims no saved path (it knows none).
      expect(screen.queryByText(/saved as/i)).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  describe("recording duration counter (issue #10)", () => {
    it("shows the duration counter at 00:00:00 while idle (mockup shows it always)", async () => {
      render(<RecordPanel />);

      await screen.findByText("READY");
      expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
        "00:00:00",
      );
    });

    it("shows 00:00:00 on start, then grows as polled snapshots report increasing recordedMs", async () => {
      vi.useFakeTimers();
      try {
        let recordedMs = 0;
        invokeMock.mockImplementation((command: unknown) =>
          command === "recording_state"
            ? Promise.resolve({ state: "recording", path: SAVED, recordedMs })
            : Promise.resolve(undefined),
        );

        render(<RecordPanel />);
        // Flush the mount snapshot (a microtask, not a timer).
        await act(async () => {});
        expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
          "00:00:00",
        );

        // The backend has recorded 65s of frames by the next poll.
        recordedMs = 65_000;
        await act(async () => {
          await vi.advanceTimersByTimeAsync(500);
        });

        expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
          "00:01:05",
        );
      } finally {
        vi.useRealTimers();
      }
    });

    it("freezes the duration while paused and resumes advancing after resume", async () => {
      // Pause/resume (issue #9) is count-based on the backend: the polled
      // recordedMs simply stops changing while paused. The panel should
      // display whatever the poll reports, so the counter is frozen for as
      // long as the backend reports the same value, and picks back up once
      // the backend starts advancing it again.
      vi.useFakeTimers();
      try {
        let state: "recording" | "paused" = "recording";
        let recordedMs = 2_000;
        invokeMock.mockImplementation((command: unknown) =>
          command === "recording_state"
            ? Promise.resolve({ state, path: SAVED, recordedMs })
            : Promise.resolve(undefined),
        );

        render(<RecordPanel />);
        await act(async () => {});
        expect(screen.getByText("REC")).toBeInTheDocument();
        expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
          "00:00:02",
        );

        // The backend pauses: recordedMs stops advancing.
        state = "paused";
        await act(async () => {
          await vi.advanceTimersByTimeAsync(500);
        });
        expect(screen.getByText("PAUSED")).toBeInTheDocument();
        expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
          "00:00:02",
        );

        // A second poll while still paused: still frozen at the same value.
        await act(async () => {
          await vi.advanceTimersByTimeAsync(500);
        });
        expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
          "00:00:02",
        );

        // Resume: the backend advances recordedMs again.
        state = "recording";
        recordedMs = 3_500;
        await act(async () => {
          await vi.advanceTimersByTimeAsync(500);
        });
        expect(screen.getByText("REC")).toBeInTheDocument();
        expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
          "00:00:03",
        );
      } finally {
        vi.useRealTimers();
      }
    });

    it("resets the duration to 00:00:00 for a new recording, even after a previous one advanced", async () => {
      // Seed a mid-recording mount (like the existing "syncs ... on mount"
      // tests) so the panel opens already showing a nonzero duration, without
      // needing to wait out real poll intervals to grow it.
      invokeMock.mockImplementation((command: unknown) =>
        command === "recording_state"
          ? Promise.resolve({ state: "recording", path: SAVED, recordedMs: 10_000 })
          : Promise.resolve(undefined),
      );

      render(<RecordPanel />);
      await act(async () => {});
      expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
        "00:00:10",
      );

      // Stop the recording.
      invokeMock.mockImplementation((command: unknown) => {
        switch (command) {
          case "stop_recording":
            return Promise.resolve({ path: SAVED });
          case "recording_state":
            return Promise.resolve({ state: "idle", path: null, recordedMs: 0 });
          default:
            return Promise.resolve(undefined);
        }
      });
      fireEvent.click(screen.getByRole("button", { name: /stop/i }));
      await screen.findByText(/saved as/i);

      // Start a fresh recording: the counter must not carry over the previous
      // session's elapsed time.
      invokeMock.mockImplementation((command: unknown) =>
        command === "recording_state"
          ? Promise.resolve({ state: "idle", path: null, recordedMs: 0 })
          : Promise.resolve(undefined),
      );
      await startRecording();
      pushStatus({ state: "recording", path: SAVED });

      expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
        "00:00:00",
      );
    });

    it("ignores a stale poll's recording_state response after a stop+restart", async () => {
      // Regression for issue #10 follow-up: the 500ms poll can still be in
      // flight when the user stops and immediately starts a new recording.
      // Its stale response must not clobber the new session's fresh counter
      // or status. `shouldAdvanceTime` lets the helpers' internal `waitFor`
      // (which relies on real-feeling timers) still resolve under fake time.
      vi.useFakeTimers({ shouldAdvanceTime: true });
      try {
        let recordingStateCalls = 0;
        let resolveStalePoll: ((value: unknown) => void) | null = null;
        invokeMock.mockImplementation((command: unknown) => {
          if (command === "recording_state") {
            recordingStateCalls += 1;
            // The second call is the poll fired while still on the first
            // session; hold it open so it can resolve after the restart.
            if (recordingStateCalls === 2) {
              return new Promise((resolve) => {
                resolveStalePoll = resolve;
              });
            }
            return Promise.resolve({ state: "idle", path: null, recordedMs: 0 });
          }
          if (command === "stop_recording") return Promise.resolve({ path: SAVED });
          return Promise.resolve(undefined);
        });

        render(<RecordPanel />);
        await act(async () => {}); // flush the mount snapshot (call #1)

        await startRecording();
        pushStatus({ state: "recording", path: SAVED });

        // Fire the poll (call #2); it stays pending.
        await act(async () => {
          await vi.advanceTimersByTimeAsync(500);
        });
        expect(recordingStateCalls).toBe(2);

        // Stop, then immediately start a fresh recording while the stale poll
        // is still unresolved.
        fireEvent.click(screen.getByRole("button", { name: /stop/i }));
        await screen.findByText(/saved as/i);
        await startRecording(FOLDER, "second_tape");
        pushStatus({ state: "recording", path: SAVED });

        expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
          "00:00:00",
        );

        // The stale poll now resolves with the old session's data.
        await act(async () => {
          resolveStalePoll!({ state: "recording", path: SAVED, recordedMs: 65_000 });
        });

        // The new session's counter and status must be unaffected.
        expect(screen.getByLabelText(/recording duration/i)).toHaveTextContent(
          "00:00:00",
        );
        expect(screen.getByText("REC")).toBeInTheDocument();
      } finally {
        vi.useRealTimers();
      }
    });
  });
});

describe("formatDuration", () => {
  it("formats milliseconds as HH:MM:SS, rounding down to whole seconds", () => {
    expect(formatDuration(0)).toBe("00:00:00");
    expect(formatDuration(999)).toBe("00:00:00");
    expect(formatDuration(1_000)).toBe("00:00:01");
    expect(formatDuration(65_000)).toBe("00:01:05");
  });

  it("renders an hour or more correctly", () => {
    expect(formatDuration(3_600_000)).toBe("01:00:00");
    expect(formatDuration(3_661_000)).toBe("01:01:01");
    expect(formatDuration(10 * 3_600_000)).toBe("10:00:00");
    // Hours beyond two digits still render correctly, just wider.
    expect(formatDuration(100 * 3_600_000)).toBe("100:00:00");
  });
});
