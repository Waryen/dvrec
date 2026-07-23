import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

/// Source detection & selection (issue #4): the backend enumerates DV sources
/// through the DvSource port's catalog; this panel lists them, marks the
/// active one, and selects on click. Every scan/select returns the backend's
/// snapshot, so the list and active mark always render from backend truth.

interface DvSourceInfo {
  id: string;
  name: string;
  detail: string;
}

interface SourcesSnapshot {
  sources: DvSourceInfo[];
  activeId: string | null;
}

function SourceIcon() {
  return (
    <div className="source-icon" aria-hidden="true">
      <span className="source-icon-lens source-icon-lens-left" />
      <span className="source-icon-lens source-icon-lens-right" />
      <span className="source-icon-slot" />
    </div>
  );
}

function SourcePanel() {
  const [snapshot, setSnapshot] = useState<SourcesSnapshot>({
    sources: [],
    activeId: null,
  });
  const [scanning, setScanning] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function scan() {
    setScanning(true);
    try {
      setSnapshot(await invoke<SourcesSnapshot>("scan_dv_sources"));
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setScanning(false);
    }
  }

  async function select(id: string) {
    try {
      setSnapshot(await invoke<SourcesSnapshot>("select_dv_source", { id }));
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  }

  useEffect(() => {
    scan();
  }, []);

  return (
    <section className="source-panel">
      <header className="source-header">
        <span className="source-title">SOURCE</span>
        <button
          type="button"
          className="source-scan"
          onClick={scan}
          disabled={scanning}
        >
          {scanning ? (
            <span className="source-scan-spinner" aria-hidden="true" />
          ) : (
            <span aria-hidden="true">⟳</span>
          )}
          Scan
        </button>
      </header>
      {snapshot.sources.length === 0 ? (
        <p className="source-empty">
          No DV source detected
          <span className="source-empty-hint">
            Connect a camcorder over Firewire and scan again.
          </span>
        </p>
      ) : (
        <ul
          className="source-list"
          role="listbox"
          aria-label="Detected DV sources"
        >
          {snapshot.sources.map((source) => {
            const active = source.id === snapshot.activeId;
            return (
              <li
                key={source.id}
                role="option"
                aria-selected={active}
                className={active ? "source-item active" : "source-item"}
                onClick={() => select(source.id)}
              >
                <SourceIcon />
                <div className="source-text">
                  <span className="source-name">{source.name}</span>
                  <span className="source-detail">{source.detail}</span>
                </div>
                {active && (
                  <span className="source-check" aria-hidden="true">
                    ✓
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {error && <p className="source-error">{error}</p>}
    </section>
  );
}

export default SourcePanel;
