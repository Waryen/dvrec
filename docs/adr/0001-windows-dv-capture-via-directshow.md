---
status: accepted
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

`accepted` — confirmed on the real Firewire rig (2026-07-03, issue #2 spike): `msdv.sys` bound
the camcorder as an AV/C video-input device, the DirectShow graph delivered live decoded frames
to the preview at a smooth rate, and Windows' own DV codec (qdv.dll) handled the DV25 decode
in-graph. One launch-blocking gotcha is recorded in `dv/firewire.rs`: COM must stay off the
main thread (tao's `OleInitialize` requires an STA main thread), so all DirectShow work lives
on a dedicated worker thread.
