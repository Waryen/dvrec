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
- Cassette date/time (issue #11) is embedded **after** mux time, not at it: the MF Sink Writer
  offers no supported way to override the `mvhd`/`tkhd`/`mdhd` creation/modification times it
  stamps with the wall clock at finalize. So the recorder patches the finished file in place
  (`dv/recording/mp4_meta.rs`) — fixed-width overwrites of those timestamp fields only, validated
  all-or-nothing before any write, and skipped harmlessly when there is no datetime or no `moov`.
  The extraction side still rides the shared decode per ADR-0002 (one DV parse covers preview and
  metadata, a stage above the `DvSource` port).
