import net from "net";
import os from "os";
import path from "path";
import { expect } from "chai";
import { spawn } from "child_process";
import { Builder, By, Capabilities } from "selenium-webdriver";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

// tauri-driver binds :4444 a short, variable moment after it is spawned. The
// Selenium Builder makes a single new-session request with no retry, so
// connecting immediately races the server and fails with ECONNREFUSED. Poll
// the port until it accepts a connection before building the driver.
function waitForPort(port, host, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    const attempt = () => {
      const socket = net.connect(port, host);
      socket.once("connect", () => {
        socket.destroy();
        resolve();
      });
      socket.once("error", () => {
        socket.destroy();
        if (Date.now() >= deadline) {
          reject(
            new Error(`tauri-driver did not listen on ${host}:${port} in ${timeoutMs}ms`),
          );
        } else {
          setTimeout(attempt, 200);
        }
      });
    };
    attempt();
  });
}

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

  // Wait for tauri-driver to start listening before opening a session.
  await waitForPort(4444, "127.0.0.1", 30000);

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
