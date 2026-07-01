# Preview transport: MJPEG video stream + native audio with metering over IPC

> **Superseded in part by [ADR-0005](0005-preview-frames-over-ipc-channel.md):** the MJPEG /
> custom-async-URI *video transport* below is not achievable on Tauri 2.11 (its scheme responder
> delivers a single finite body). Video now ships as JPEG frames over an IPC Channel. The intent
> here — raw pixels off the wire, native audio, real-time pacing — still holds.

Decoded **video** reaches the UI as an **MJPEG stream over a custom Tauri async URI scheme**
(`register_asynchronous_uri_scheme_protocol`) consumed by an `<img>`. This keeps the UI fully in
React while moving ~41 MB/s of PAL pixels *off* the JSON IPC path onto a channel the webview
decodes natively, off the JS thread.

**Audio** is played natively in Rust (WASAPI) straight from the DV audio pin; only L/R peak
levels cross to the UI as a tiny `Channel` message to drive the meters (issue #6).

A/V stay aligned by **real-time pacing**, not a shared clock: the tape plays at 1×, so both the
MJPEG frames and the PCM audio are fed at real-time rate from one source. A small preview skew is
acceptable for a monitor; recording sync is handled separately at mux time.

## Considered Options

- **Raw decoded pixels over IPC** — bridge copy/GC pressure threatens smooth 25 fps.
- **Native EVR/VMR window composited under the webview** — truest quality and lowest latency, but
  HWND/webview compositing (z-order, transparency, resize) is fiddly and breaks the React model.
- **PCM streamed to the webview, played via Web Audio** — inherits a cross-boundary A/V
  sync-tuning project.
