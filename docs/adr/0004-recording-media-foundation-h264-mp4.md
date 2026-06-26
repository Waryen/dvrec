# Recording: Media Foundation H.264 + MP4 sink (not libx264)

The shared DV decode stage tees to two consumers: preview (see ADR-0003) and recording.
Recording encodes **H.264 via the Media Foundation H.264 encoder MFT** and muxes to **MP4 via the
MF Sink Writer** (DV PCM → AAC in the same container).

We deliberately **reject libx264** despite its quality edge: it is GPL, which is incompatible with
shipping dvrec as a closed-source, one-time-purchase product (PRD §6). The Media Foundation
encoder ships with Windows, is royalty-clean (Microsoft carries the MPEG-LA license), is
hardware-accelerated where available, and pairs naturally with the native DirectShow/MF stack from
ADR-0001.

## Consequences

- Recording reuses the same decoded frames as preview — one decode, two consumers.
- Cassette date/time (issue #11) is embedded at mux time from the VAUX metadata preserved per
  ADR-0002; the embedding itself is a later slice, but the data path is reserved here.
