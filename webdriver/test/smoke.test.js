import os from "os";
import path from "path";
import { expect } from "chai";
import { spawn } from "child_process";
import { Builder, By, Capabilities } from "selenium-webdriver";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

// Path to the built application binary. CI sets TAURI_APP_BINARY to the
// release binary produced by `tauri build`; fall back to the conventional
// release path so the test can also be run locally after a build.
const binaryName = process.platform === "win32" ? "dvrec.exe" : "dvrec";
const application =
  process.env.TAURI_APP_BINARY ||
  path.resolve(
    __dirname,
    "..",
    "..",
    "src-tauri",
    "target",
    "release",
    binaryName,
  );

// On Windows, Tauri renders through WebView2, so tauri-driver proxies to
// Microsoft Edge Driver. GitHub runners expose its directory via EDGEWEBDRIVER;
// point tauri-driver at it explicitly so versions always match the runner.
const nativeDriverArgs = process.env.EDGEWEBDRIVER
  ? ["--native-driver", path.resolve(process.env.EDGEWEBDRIVER, "msedgedriver.exe")]
  : [];

// keep track of the webdriver instance we create
let driver;
// keep track of the tauri-driver process we start
let tauriDriver;
let exiting = false;

before(async function () {
  // allow time for the WebView2 / Edge Driver session to come up
  this.timeout(120000);

  tauriDriver = spawn(
    path.resolve(os.homedir(), ".cargo", "bin", "tauri-driver"),
    nativeDriverArgs,
    { stdio: [null, process.stdout, process.stderr] },
  );
  tauriDriver.on("error", (error) => {
    console.error("tauri-driver error:", error);
    process.exit(1);
  });
  tauriDriver.on("exit", (code) => {
    if (!exiting) {
      console.error("tauri-driver exited with code:", code);
      process.exit(1);
    }
  });

  const capabilities = new Capabilities();
  capabilities.set("tauri:options", { application });
  capabilities.setBrowserName("wry");

  driver = await new Builder()
    .withCapabilities(capabilities)
    .usingServer("http://127.0.0.1:4444/")
    .build();
});

after(async function () {
  exiting = true;
  if (driver) await driver.quit();
  if (tauriDriver) tauriDriver.kill();
});

describe("dvrec window", () => {
  it("launches and renders the backend app info over IPC", async function () {
    this.timeout(30000);

    // The footer is "Loading…" until the get_app_info IPC round-trip resolves
    // and is then replaced with "<name> v<version>". Waiting for that text to
    // appear proves both that the window launched and that IPC works.
    await driver.wait(
      async () => {
        const text = await driver
          .findElement(By.css("footer.app-info"))
          .getText();
        return /^dvrec v\d+\.\d+\.\d+$/.test(text.trim());
      },
      15000,
      "footer never rendered the app info returned by get_app_info",
    );

    const heading = await driver.findElement(By.css("h1")).getText();
    expect(heading.trim()).to.equal("dvrec");
  });
});
