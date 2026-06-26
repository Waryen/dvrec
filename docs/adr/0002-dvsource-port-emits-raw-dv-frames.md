# DvSource port emits raw DV frames; provider factory + single connected source

The `DvSource` port mirrors what the device actually does: it **emits raw DV frames** (DIF
blocks, ~144 KB per PAL frame), **accepts AV/C transport commands**, and **exposes cassette
metadata**. Decoding is a shared stage *above* the port, not inside it — so "acquire the stream"
and "interpret the stream" stay separate responsibilities.

Enumeration is a separate factory (`DvSourceProvider`) because it precedes having a source.
Transport control and streaming, though different in shape (request/response vs. continuous
outbound), stay in one port because they are the same physical device sharing one lifetime —
splitting them would force callers to hold two handles to one camcorder.

## Consequences

- **The mock adapter is a `.dv` file replayer.** Capture one tape on the rig, then replay the
  exact byte stream on any dev machine or CI — through the *real* decode path. A high-fidelity,
  deterministic, hardware-free test double (enables issue #3, unblocks ~80% of the app off-rig).
- **Cassette metadata survives.** VAUX Rec Date / Rec Time stay available for embedding into the
  MP4 (issue #11); one DV parse covers both preview and metadata.
- **Recording transcodes from the original** DV rather than a re-rendered RGB approximation.
- The file mock implements fast-forward / rewind as best-effort read-position jumps — a
  documented limitation of replaying a file, not a flaw in the port.
