# Preview video: JPEG frames over an IPC Channel (supersedes ADR-0003's transport)

Decoded **video** reaches the UI as **individual JPEG frames pushed over a Tauri IPC
`Channel`** (`InvokeResponseBody::Raw`), which the webview turns into a per-frame blob URL on an
`<img>`. This supersedes the *mechanism* chosen in ADR-0003 — an MJPEG
`multipart/x-mixed-replace` stream over a custom async URI scheme.

The reason is a hard platform constraint discovered while wiring issue #3: Tauri 2.11's
`register_asynchronous_uri_scheme_protocol` responder is a `FnOnce` that delivers **one finite
body** (`http::Response<Cow<'static, [u8]>>`) and then closes the connection. It cannot hold a
response open to feed frames over time, so an `<img>` pointed at such a scheme receives a single
fixed body — not live video. MJPEG-over-async-URI is therefore not achievable on this stack.

Frames are JPEG-encoded from the same decode stage (ADR-0002) and paced at real time (40 ms ≈ 25
fps PAL) by the streaming thread; `start_preview`/`stop_preview` commands drive the lifecycle.

## What ADR-0003 still governs

The *intent* of ADR-0003 stands: keep raw pixels off the wire, play audio natively (WASAPI), and
keep A/V aligned by real-time pacing rather than a shared clock. Only the video **transport
mechanism** changes here.

## Consequences

- **Compressed frames cross the IPC boundary, raw pixels do not.** ADR-0003 rejected pushing
  ~41 MB/s of *raw* PAL pixels over IPC; JPEG frames at 25 fps are ~1–2 MB/s, well within the
  channel's capacity, and `InvokeResponseBody::Raw` avoids JSON/base64 bloat.
- **The webview decodes JPEG natively** (blob URL on an `<img>`), off the JS thread.
- **Audio and metering (issue #6) are unaffected** — still native, per ADR-0003.
- The MJPEG multipart-framing helper built during issue #3 was removed as dead code; revisit it
  only if a future Tauri exposes a streaming custom-scheme body.
- Not yet verified live end-to-end on Windows (dev host is macOS); the source→decode→JPEG→Channel
  path is unit-tested, but the running-webview render is a manual/on-rig check.
