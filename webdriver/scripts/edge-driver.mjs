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

export function edgeDriverDownloadUrl(version, { platform = "win64" } = {}) {
  if (!version) {
    throw new Error("edgeDriverDownloadUrl requires a non-empty version");
  }
  return `https://msedgedriver.microsoft.com/${version}/edgedriver_${platform}.zip`;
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
