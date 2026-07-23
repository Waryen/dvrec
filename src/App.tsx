import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import CassettePanel from "./CassettePanel";
import PreviewPanel from "./PreviewPanel";
import RecordPanel from "./RecordPanel";
import SourcePanel from "./SourcePanel";
import TransportPanel from "./TransportPanel";
import { AudioLevels, SILENT_LEVELS } from "./previewAudio";
import "./App.css";

interface AppInfo {
  name: string;
  version: string;
}

function App() {
  // Lifted out of PreviewPanel: the mockup's control bar renders the L/R
  // meters alongside the transport buttons, so the level the preview panel's
  // audio channel measures is reported up here and passed down to
  // TransportPanel rather than rendered inside the preview panel itself.
  const [levels, setLevels] = useState<AudioLevels>(SILENT_LEVELS);

  const [info, setInfo] = useState<AppInfo | null>(null);
  const [infoError, setInfoError] = useState<string | null>(null);

  useEffect(() => {
    invoke<AppInfo>("get_app_info")
      .then(setInfo)
      .catch((e) => setInfoError(String(e)));
  }, []);

  return (
    <main className="app">
      <header className="top-bar">
        <div className="app-logo" aria-hidden="true">
          <span className="app-logo-glyph" />
        </div>
        <div className="app-heading">
          <span className="app-name">dvrec</span>
          <span className="app-subtitle">Mini DV Digitizer</span>
        </div>
        <div className="top-bar-spacer" />
        <div className="firewire-pill">
          <span className="firewire-dot" aria-hidden="true" />
          <span>Firewire connected</span>
        </div>
      </header>
      <div className="app-body">
        <div className="left-rail">
          <SourcePanel />
          <CassettePanel />
        </div>
        <div className="main-column">
          <PreviewPanel onLevelsChange={setLevels} />
          <TransportPanel levels={levels} />
          <RecordPanel />
        </div>
      </div>
      <footer className="app-info">
        {infoError
          ? `Failed to load app info: ${infoError}`
          : info
            ? `${info.name} v${info.version}`
            : "Loading…"}
      </footer>
    </main>
  );
}

export default App;
