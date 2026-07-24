// CI-only entry point: detects the WebView2 Runtime version installed on
// the runner and downloads the matching msedgedriver build, so tauri-driver
// always proxies to a driver/runtime pair that actually agree (see
// edge-driver.mjs for why that matters). Exports EDGEWEBDRIVER via
// $GITHUB_ENV so webdriver/test/smoke.test.js picks it up.
import { execFile } from "node:child_process";
import { mkdir, writeFile, appendFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import {
  resolveInstalledWebView2Version,
  edgeDriverDownloadUrl,
} from "./edge-driver.mjs";

const execFileAsync = promisify(execFile);
const __dirname = fileURLToPath(new URL(".", import.meta.url));

async function runRegQuery(registryPath) {
  const { stdout } = await execFileAsync("reg", [
    "query",
    registryPath,
    "/v",
    "pv",
  ]);
  return stdout;
}

async function main() {
  const version = await resolveInstalledWebView2Version({ runRegQuery });
  console.log(`Detected installed WebView2 Runtime version: ${version}`);

  const url = edgeDriverDownloadUrl(version);
  const destDir = path.resolve(__dirname, "..", ".edgedriver");
  await mkdir(destDir, { recursive: true });
  const zipPath = path.join(destDir, "edgedriver.zip");

  console.log(`Downloading matching msedgedriver from ${url}`);
  const response = await fetch(url);
  if (!response.ok) {
    throw new Error(
      `Failed to download msedgedriver ${version}: ${response.status} ${response.statusText}`,
    );
  }
  await writeFile(zipPath, Buffer.from(await response.arrayBuffer()));

  await execFileAsync("powershell", [
    "-NoProfile",
    "-Command",
    `Expand-Archive -Path '${zipPath}' -DestinationPath '${destDir}' -Force`,
  ]);

  console.log(`msedgedriver ${version} ready at ${destDir}`);

  const githubEnvPath = process.env.GITHUB_ENV;
  if (githubEnvPath) {
    await appendFile(githubEnvPath, `EDGEWEBDRIVER=${destDir}\n`);
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
