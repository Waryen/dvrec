# Product Requirements Document (PRD) — V1

**Product:** Video Cassette Digitization App (Mini DV / DV)  
**Version:** 1.0  
**UI Language:** English only  
**Target Platform:** Windows  
**Status:** Scope validated

---

## 1. Overview

This native Windows application allows users to digitize old video cassettes (Mini DV, DV) by connecting their camera to a computer via a Firewire PCIe card. The application provides a modern user interface that centralizes source detection, real-time preview, camera control, and video stream recording into a user-chosen output format.

### Primary Use Case
A user connects their Mini DV camera (e.g., Sony Mini DV) via a PCIe Firewire card, previews the cassette content, and starts recording to create a local video file on their computer.

---

## 2. Target Audience

- Individuals looking to digitize family memories (childhood tapes, holidays, family events).
- Non-technical users seeking a simple and modern solution.

---

## 3. V1 Features

### 3.1 Firewire Source Detection

- The application automatically detects devices connected via Firewire (PCIe).
- The user can select the active source from the user interface.

### 3.2 Real-Time Preview (Live Preview)

- The application displays the video stream from the camera in real time, **even before recording starts**.
- The audio stream is also previewed in real time.
- The preview allows the user to verify signal quality before starting the capture.

### 3.3 Camera Controls

From the application's user interface, the user can control the camera via the Firewire connection:

- **Play** — Start cassette playback
- **Pause** — Pause playback
- **Stop** — Stop playback
- **Fast Forward** — Advance through the cassette
- **Rewind** — Go back through the cassette

### 3.4 Recording

- Before starting, the user defines:
  - The **destination folder** for the output file
  - The **file name**
  - The **output format** (V1: MP4 only)
- The user can **start**, **pause/interrupt**, and **resume** a recording.
- The application saves the recording as a local file on the user's computer.

### 3.5 Recording Indicators

- **Duration counter:** displays in real time how long the current recording has been running.
- **Cassette metadata:** captures and embeds in the MP4 file the original recording date and time from the cassette (if available via the Firewire stream).

---

## 4. Supported Output Formats

| Format | V1 |
|--------|----|
| MP4    | ✅  |
| AVI    | ❌ (future versions) |
| MOV    | ❌ (future versions) |
| MKV    | ❌ (future versions) |

---

## 5. Out of Scope for V1

The following items are **explicitly excluded** from V1 and may be addressed in future versions:

- Multi-language UI support (V1: English only)
- Additional output formats (AVI, MOV, MKV, etc.)
- Editing or modifying metadata after recording
- Basic video editing tools (trim, cut, etc.)
- macOS and Linux support
- Advanced compression or video quality settings

---

## 6. Distribution Model (Preliminary)

- **License type:** One-time purchase
- **Target audience:** Individual consumers
- **Distribution:** Via a third-party platform (e.g., Gumroad, Paddle) — to be defined after V1
- **Pricing:** Affordable (to be defined — estimated range: €20–30)

> ⚠️ This section is preliminary and will be refined once the product is stable.

---

## 7. Technical Stack (For Context)

| Component | Technology |
|-----------|------------|
| Framework | Tauri |
| Frontend  | React + TypeScript |
| Backend / Low-level | Rust |
| Platform | Windows (V1) |

---

## 8. V1 Success Criteria

- The user can connect a Mini DV camera via Firewire and detect it in the application.
- Video and audio preview works in real time without significant delay.
- Camera controls (play, pause, stop, fast forward, rewind) are functional from the UI.
- The user can record the stream to MP4 with a chosen folder, filename, and duration.
- Interrupting and resuming a recording works correctly.
- The duration counter and date/time metadata are displayed and embedded in the output file.
- The application is usable by the creator themselves to digitize their own cassettes.
