# dvrec

A native **Windows** application for digitizing Mini DV / DV video cassettes. Connect a
camcorder through a Firewire (PCIe) card, preview the tape in real time, drive the deck,
and record the stream to MP4.

This repository currently contains the **walking skeleton**: a Tauri 2 + React/TypeScript
+ Rust application that proves the full path **UI → Tauri IPC → Rust → back**. The app
shell fetches its name and version from the Rust backend over IPC and renders them. No
domain features (source detection, preview, recording) exist yet.

## Tech stack

| Layer        | Technology              |
| ------------ | ----------------------- |
| Framework    | Tauri 2                 |
| Frontend     | React + TypeScript (Vite) |
| Backend      | Rust                    |
| Frontend tests | Vitest + React Testing Library |
| Backend tests  | `cargo test`          |
| Target OS    | Windows                 |

## Prerequisites

- **Node.js** 24.11.1 (pinned in `.node-version` and `package.json`'s `volta` field) and **pnpm** 11.9.0 (`npm i -g pnpm@11.9.0`; or `corepack enable`, which honors the pinned `packageManager` field)
- **Rust** (stable) via [rustup](https://rustup.rs)
- Tauri's system prerequisites — see <https://tauri.app/start/prerequisites/>.
  On Windows this means the **WebView2** runtime (preinstalled on Windows 10/11) and the
  **MSVC** C++ build tools.

## Install

```sh
pnpm install
```

## Run the app (development)

```sh
pnpm tauri dev
```

This launches the desktop window with hot-reloading frontend. The app shell renders the
backend-reported `name vX.Y.Z` at the bottom, confirming the IPC round-trip.

## Tests

Frontend (Vitest):

```sh
pnpm test          # single run
pnpm test:watch    # watch mode
```

Backend (Rust):

```sh
cargo test --manifest-path src-tauri/Cargo.toml
```

End-to-end smoke test (Windows only) — launches the built app through WebDriver
and asserts the window renders the backend `name vX.Y.Z` over IPC. Requires
[`tauri-driver`](https://v2.tauri.app/develop/tests/webdriver/) and Microsoft
Edge Driver. Build the app first, then:

```sh
cargo install tauri-driver --locked
npm ci --prefix webdriver
npm test --prefix webdriver
```

CI runs this automatically on `windows-latest` after `tauri build`.

## Build the Windows app

```sh
pnpm tauri build
```

The installer/bundle is emitted under `src-tauri/target/release/bundle/`.

## Continuous integration

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs on every push to `main` and
every pull request. On `windows-latest` it runs the Vitest suite, the `cargo test` suite,
and a full `pnpm tauri build` — a green run is the proof that the Windows app builds.

## Project layout

```
src/            React + TypeScript frontend
  App.tsx       App shell — invokes get_app_info over IPC
  App.test.tsx  Frontend tests
src-tauri/      Rust backend
  src/lib.rs    app_info() + the get_app_info Tauri command (+ tests)
```
