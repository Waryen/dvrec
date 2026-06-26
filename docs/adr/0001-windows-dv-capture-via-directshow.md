---
status: proposed
---

# Windows DV capture via native DirectShow

A Mini DV camcorder on 1394 presents itself as a WDM capture device (`msdv.sys`) that
DirectShow exposes as a capture filter emitting a DV25 stream — the 20-year-proven path on
Windows. We capture through a **native DirectShow graph built with `windows-rs`**, and treat
the rest of the media stack (DV decode, MF encode/mux) as native pieces around it rather than
taking a heavyweight all-in-one dependency.

## Considered Options

- **Native DirectShow (chosen).**
- **Media Foundation** — no real DV-over-1394 capture support.
- **Raw 1394 / AV/C SDK** — far more effort to reach a first frame.
- **ffmpeg / GStreamer** — heavyweight dependency that only wraps DirectShow on Windows anyway.

The clincher is transport control (issue #7): AV/C deck control runs through DirectShow's
`IAMExtTransport`, which ffmpeg cannot do. DirectShow is therefore in the architecture
regardless, so adding a second media stack purely for decode/mux is not worth it.

## Status

`proposed` — pending confirmation on the real Firewire rig that `msdv.sys` binds on the target
Windows version and host controller, and that a live frame reaches the screen. This is exactly
what the capture spike (issue #2) validates; flip to `accepted` once it does.
