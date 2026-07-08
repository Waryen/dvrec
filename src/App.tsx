import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import CassettePanel from "./CassettePanel";
import PreviewPanel from "./PreviewPanel";
import RecordPanel from "./RecordPanel";
import SourcePanel from "./SourcePanel";
import TransportPanel from "./TransportPanel";
import "./App.css";

interface AppInfo {
  name: string;
  version: string;
}

function App() {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    invoke<AppInfo>("get_app_info")
      .then(setInfo)
      .catch((e) => setError(String(e)));
  }, []);

  return (
    <main className="container">
      <h1>dvrec</h1>
      <p>Mini DV / DV video cassette digitization</p>
      <div className="workspace">
        <div className="source-column">
          <SourcePanel />
          <CassettePanel />
        </div>
        <div className="preview-column">
          <PreviewPanel />
          <TransportPanel />
          <RecordPanel />
        </div>
      </div>
      <footer className="app-info">
        {error
          ? `Failed to load app info: ${error}`
          : info
            ? `${info.name} v${info.version}`
            : "Loading…"}
      </footer>
    </main>
  );
}

export default App;
