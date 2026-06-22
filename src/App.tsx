import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import "./App.css";

interface AppInfo {
  name: string;
  version: string;
}

function App() {
  const [info, setInfo] = useState<AppInfo | null>(null);

  useEffect(() => {
    invoke<AppInfo>("get_app_info").then(setInfo);
  }, []);

  return (
    <main className="container">
      <h1>dvrec</h1>
      <p>Mini DV / DV video cassette digitization</p>
      <footer className="app-info">
        {info ? `${info.name} v${info.version}` : "Loading…"}
      </footer>
    </main>
  );
}

export default App;
