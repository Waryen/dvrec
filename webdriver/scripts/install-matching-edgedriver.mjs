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
  edgeDriverLatestReleaseUrl,
  parseLatestReleaseVersion,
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

async function downloadDriver(version) {
  const url = edgeDriverDownloadUrl(version);
  console.log(`Downloading msedgedriver ${version} from ${url}`);
  return fetch(url);
}

// Resolve the driver build to actually install: prefer an exact match for
// the installed WebView2 Runtime version, but Microsoft doesn't publish a
// driver for every patch version, so fall back to the latest release for
// the same major version when the exact one 404s.
async function resolveDriverDownload(version) {
  const exact = await downloadDriver(version);
  if (exact.ok) return exact;
  if (exact.status !== 404) {
    throw new Error(
      `Failed to download msedgedriver ${version}: ${exact.status} ${exact.statusText}`,
    );
  }

  console.warn(
    `No msedgedriver build published for exact version ${version} (404); ` +
      `falling back to the latest release for its major version.`,
  );
  const latestReleaseUrl = edgeDriverLatestReleaseUrl(version);
  const latestReleaseResponse = await fetch(latestReleaseUrl);
  if (!latestReleaseResponse.ok) {
    throw new Error(
      `Failed to resolve a fallback msedgedriver release from ${latestReleaseUrl}: ` +
        `${latestReleaseResponse.status} ${latestReleaseResponse.statusText}`,
    );
  }
  const fallbackVersion = parseLatestReleaseVersion(await latestReleaseResponse.text());
  console.log(`Falling back to msedgedriver ${fallbackVersion}`);
  return downloadDriver(fallbackVersion);
}

async function main() {
  const version = await resolveInstalledWebView2Version({ runRegQuery });
  console.log(`Detected installed WebView2 Runtime version: ${version}`);

  const response = await resolveDriverDownload(version);
  if (!response.ok) {
    throw new Error(
      `Failed to download msedgedriver: ${response.status} ${response.statusText}`,
    );
  }

  const destDir = path.resolve(__dirname, "..", ".edgedriver");
  await mkdir(destDir, { recursive: true });
  const zipPath = path.join(destDir, "edgedriver.zip");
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
