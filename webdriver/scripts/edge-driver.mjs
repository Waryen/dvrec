// The msedgedriver bundled with a given GitHub Actions Windows image is
// pinned at image-build time, while the WebView2 Runtime the app actually
// launches against is evergreen and updates itself independently. When the
// two drift apart, msedgedriver fails the very first session request with
// "DevToolsActivePort file doesn't exist" (issue #42) instead of a version
// mismatch error. Resolving and downloading the driver that matches the
// *installed* runtime, at CI run time, keeps them locked together.

const PV_VALUE_PATTERN = /pv\s+REG_SZ\s+(\S+)/i;

// WebView2 Runtime's registry product ID, documented by Microsoft. Checked
// under both the WOW6432Node-redirected and native 64-bit views, plus
// per-user, since which one holds the value depends on how the runtime was
// installed on the runner image.
export const WEBVIEW2_REGISTRY_PATHS = [
  "HKLM\\SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
  "HKLM\\SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
  "HKCU\\SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
];

export function parseWebView2Version(regQueryOutput) {
  const match = PV_VALUE_PATTERN.exec(regQueryOutput);
  if (!match) {
    throw new Error(
      "reg query output did not contain a pv value:\n" + regQueryOutput,
    );
  }
  return match[1];
}

export function edgeDriverDownloadUrl(version) {
  if (!version) {
    throw new Error("edgeDriverDownloadUrl requires a non-empty version");
  }
  return `https://msedgedriver.microsoft.com/${version}/edgedriver_win64.zip`;
}

function majorVersion(version) {
  const major = String(version).split(".")[0];
  if (!major || !/^\d+$/.test(major)) {
    throw new Error(`Could not extract a major version from "${version}"`);
  }
  return major;
}

// Microsoft doesn't publish a driver build for every WebView2 patch
// version, so an exact-version download can 404 even though the runtime is
// genuinely installed. LATEST_RELEASE_<major>_WINDOWS resolves to a driver
// build Microsoft guarantees exists for that major version, to fall back to.
export function edgeDriverLatestReleaseUrl(version) {
  return `https://msedgedriver.microsoft.com/LATEST_RELEASE_${majorVersion(version)}_WINDOWS`;
}

// The LATEST_RELEASE_* endpoints have historically returned the version
// wrapped in UTF-16/BOM noise that a UTF-8 text decode turns into stray
// control characters around each digit. Keep only what a version number is
// made of.
export function parseLatestReleaseVersion(responseText) {
  const cleaned = responseText.replace(/[^\d.]/g, "");
  // A real version is a dotted run of 2-4 numeric parts, not just "some
  // digits happened to be in the response" (an HTML error page can contain
  // stray digits like a year or an error code).
  if (!/^\d+(\.\d+){1,3}$/.test(cleaned)) {
    throw new Error(
      `LATEST_RELEASE response did not contain a version: ${JSON.stringify(responseText)}`,
    );
  }
  return cleaned;
}

export async function resolveInstalledWebView2Version({
  runRegQuery,
  registryPaths = WEBVIEW2_REGISTRY_PATHS,
}) {
  const failures = [];
  for (const registryPath of registryPaths) {
    try {
      const stdout = await runRegQuery(registryPath);
      return parseWebView2Version(stdout);
    } catch (error) {
      failures.push(`${registryPath}: ${error.message}`);
    }
  }
  throw new Error(
    "Could not find an installed WebView2 Runtime version in any registry location:\n" +
      failures.join("\n"),
  );
}
