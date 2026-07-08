import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

/// Cassette metadata (issue #11): DV rec-date/rec-time subcode packs, when
/// present in the stream, carry the tape's original recording date/time. The
/// backend's preview controller surfaces the most recently seen value (or
/// `null` if no frame with valid packs has streamed by yet) via
/// `cassette_metadata`. That value can appear mid-preview — once a matching
/// frame has been decoded — and resets to `null` on a new preview session or
/// a source change, so, like TransportPanel, this keeps polling for the
/// panel's lifetime rather than reading once on mount.
///
/// Unlike TransportPanel's poll (which leaves the last known state alone on a
/// failed request), a `cassette_metadata` rejection is treated the same as a
/// `null` result: there is no partial/stale "recorded date" worth holding on
/// to, and the row should read as plainly unavailable rather than freeze on
/// a value that might no longer be true.

interface RecordedDatetime {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  second: number;
}

const MONTH_ABBR = [
  "JAN",
  "FEB",
  "MAR",
  "APR",
  "MAY",
  "JUN",
  "JUL",
  "AUG",
  "SEP",
  "OCT",
  "NOV",
  "DEC",
];

/// Formats a recorded date/time as the design's `14 JUL 2003 · 21:30`: a
/// two-digit day, uppercase 3-letter English month abbreviation, four-digit
/// year, and zero-padded 24h `HH:MM` (seconds are not shown).
export function formatRecordedDatetime(dt: RecordedDatetime): string {
  const pad = (value: number) => value.toString().padStart(2, "0");
  const month = MONTH_ABBR[dt.month - 1];
  return `${pad(dt.day)} ${month} ${dt.year} · ${pad(dt.hour)}:${pad(dt.minute)}`;
}

function sameDatetime(a: RecordedDatetime, b: RecordedDatetime): boolean {
  return (
    a.year === b.year &&
    a.month === b.month &&
    a.day === b.day &&
    a.hour === b.hour &&
    a.minute === b.minute &&
    a.second === b.second
  );
}

function CassettePanel() {
  // null both before any value has been seen and whenever it is unknown
  // (unread, reset by the backend, or a failed poll) — the row has no
  // "stale but maybe still true" state to preserve.
  const [datetime, setDatetime] = useState<RecordedDatetime | null>(null);

  // Keep polling for the panel's lifetime: the value can appear partway
  // through a preview (once a frame with valid rec-date/rec-time packs has
  // streamed by) and resets to null on a new preview session or a source
  // change, so a single mount-time read would go stale. Each response is
  // gated on being the *latest issued* request — a slow, stale poll (or its
  // rejection-driven null) must not overwrite a newer answer — and on the
  // effect still being live, so nothing lands after unmount.
  useEffect(() => {
    let live = true;
    let issued = 0;
    const poll = () => {
      const request = ++issued;
      invoke<RecordedDatetime | null>("cassette_metadata")
        .then((value) => applyIfCurrent(request, value))
        .catch(() => applyIfCurrent(request, null));
    };
    const applyIfCurrent = (request: number, value: RecordedDatetime | null) => {
      if (!live || request !== issued) {
        return;
      }
      // Preserve object identity when nothing changed, so the 1 Hz poll
      // doesn't force a re-render every second of the app's lifetime.
      setDatetime((prev) =>
        prev !== null && value !== null && sameDatetime(prev, value) ? prev : value,
      );
    };
    poll();
    const id = setInterval(poll, 1000);
    return () => {
      live = false;
      clearInterval(id);
    };
  }, []);

  return (
    <section className="cassette-panel" aria-label="Cassette">
      <header className="cassette-header">
        <span className="cassette-title">CASSETTE</span>
      </header>
      <div className="cassette-row">
        <span className="cassette-label">Recorded</span>
        <span
          className={
            datetime
              ? "cassette-value"
              : "cassette-value cassette-value-unavailable"
          }
        >
          {datetime ? formatRecordedDatetime(datetime) : "Unavailable"}
        </span>
      </div>
      <p className="cassette-note">
        Recording date &amp; time are read from the stream and embedded into
        the MP4.
      </p>
    </section>
  );
}

export default CassettePanel;
