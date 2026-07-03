# Preview hardening: explicit signal loss, deadline-anchored pacing, PAL/NTSC standards

Issue #5 promotes the preview from the walking skeleton to production quality. Three decisions
shape it:

## 1. Signal loss is a state the port reports, not the end of the stream

`DvSource::next_signal()` returns `DvSignal::Frame` or `DvSignal::NoSignal`, replacing the
`Option`-returning poll where `None` meant "exhausted". A DV source never ends: it either yields
a frame or reports that the signal is currently unusable (no tape, stopped deck, dropout), and it
recovers by yielding frames again. The pipeline keeps polling through signal loss — at frame
cadence, not a busy spin — and pushes the transition to the UI, which drops the stale frame and
shows `NO SIGNAL` instead of freezing. A source that disappears *entirely* is a different event,
still handled above the port by the registry's rescan (issue #4).

The mock scripts dropouts with `GAP`-tagged synthetic frames and models "no tape" as a clip with
no complete frame, so loss/recovery is testable end-to-end without hardware.

## 2. Frames pace on a deadline grid, and one ticket owns the stream

The skeleton's `send; sleep(40ms)` loop drifts: every frame's decode/encode/send cost adds to the
interval, so lag grows without bound. `FramePacer` anchors deadlines to a fixed schedule
(`start + n × interval`) — costs eat into the next sleep instead of accumulating — and re-anchors
after a stall longer than 250 ms rather than bursting overdue frames. The interval comes from the
stream's standard (40 ms PAL, 1001/30000 s NTSC).

`PreviewController::begin()` admits exactly one streaming loop and hands it a generation-numbered
ticket. A racing second `start_preview` is refused the compare-exchange; a streamer holding a
ticket from before a stop/restart is answered `Stopped` on its next poll and dies instead of
double-pumping frames next to its successor. Teardown from a closed channel releases the stream
only if the ticket is still current.

The loop itself (`run_preview_stream`) takes injected `sleep`/`now`, so full-rate rendering,
NTSC cadence, and loss/recovery sequencing are asserted against a simulated clock in unit tests;
real-time latency acceptance remains the maker's on-rig check.

## 3. Geometry travels as status; the surface displays at 4:3

A second IPC channel (`on_status`) carries transitions only: `signal` (with width/height/standard),
`noSignal`, `stopped`. Frames stay raw JPEG on their own channel (ADR-0005). The standard is
classified from the raw frame's byte length (144 000 B PAL / 120 000 B NTSC), and the synthetic
layout now places the DIF-sequence-flag at real DV's byte position so clip sniffing works on real
captures too. Both standards store non-square pixels, so the UI fixes the *display* aspect at 4:3
and stretches the decoded frame to it, rather than showing PAL at 5:4.

## Consequences

- The UI can distinguish "stopped" from "no signal" and renders each; a vanished source resets
  the controls via the `stopped` status instead of leaving a stuck Stop button.
- Start/stop/switch cannot leak a second producer thread or strand a stale one.
- A full-fidelity DV decoder still slots in behind `DvDecoder` unchanged; it must keep reporting
  the decoded geometry so status stays truthful.
- Status messages are emitted on change only; a UI attaching mid-stream gets the current state
  with the first transition after it attaches (the loop always emits the initial state on start).
