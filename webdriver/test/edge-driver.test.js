import { expect } from "chai";
import {
  parseWebView2Version,
  edgeDriverDownloadUrl,
  resolveInstalledWebView2Version,
} from "../scripts/edge-driver.mjs";

describe("parseWebView2Version", () => {
  it("extracts the version from reg query output", () => {
    const stdout = [
      "",
      "HKEY_LOCAL_MACHINE\\SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
      "    pv    REG_SZ    131.0.2903.112",
      "",
    ].join("\r\n");

    expect(parseWebView2Version(stdout)).to.equal("131.0.2903.112");
  });

  it("throws a descriptive error when the pv value is missing", () => {
    const stdout = "ERROR: The system was unable to find the specified registry key or value.\r\n";

    expect(() => parseWebView2Version(stdout)).to.throw(/pv value/);
  });
});

describe("edgeDriverDownloadUrl", () => {
  it("builds the win64 driver zip URL for a version", () => {
    expect(edgeDriverDownloadUrl("131.0.2903.112")).to.equal(
      "https://msedgedriver.microsoft.com/131.0.2903.112/edgedriver_win64.zip",
    );
  });

  it("honors an explicit platform", () => {
    expect(edgeDriverDownloadUrl("131.0.2903.112", { platform: "win32" })).to.equal(
      "https://msedgedriver.microsoft.com/131.0.2903.112/edgedriver_win32.zip",
    );
  });

  it("throws on an empty version", () => {
    expect(() => edgeDriverDownloadUrl("")).to.throw(/version/);
  });
});

describe("resolveInstalledWebView2Version", () => {
  const regQueryOutput = (version) =>
    ["", "HKEY_LOCAL_MACHINE\\...", `    pv    REG_SZ    ${version}`, ""].join("\r\n");

  it("returns the version from the first registry path that resolves", async () => {
    const seen = [];
    const runRegQuery = async (registryPath) => {
      seen.push(registryPath);
      return regQueryOutput("131.0.2903.112");
    };

    const version = await resolveInstalledWebView2Version({ runRegQuery });

    expect(version).to.equal("131.0.2903.112");
    expect(seen).to.have.lengthOf(1);
  });

  it("falls through to the next registry path when the first fails", async () => {
    const seen = [];
    const runRegQuery = async (registryPath) => {
      seen.push(registryPath);
      if (seen.length === 1) throw new Error("not found");
      return regQueryOutput("130.0.2849.68");
    };

    const version = await resolveInstalledWebView2Version({ runRegQuery });

    expect(version).to.equal("130.0.2849.68");
    expect(seen).to.have.lengthOf(2);
  });

  it("throws once every registry path has failed", async () => {
    const runRegQuery = async () => {
      throw new Error("not found");
    };

    let error;
    try {
      await resolveInstalledWebView2Version({ runRegQuery });
    } catch (err) {
      error = err;
    }

    expect(error).to.be.an("error");
    expect(error.message).to.match(/WebView2 Runtime/);
  });
});
