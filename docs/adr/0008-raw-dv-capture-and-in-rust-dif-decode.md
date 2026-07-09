# Raw DV capture from Firewire; video and audio decoded from DIF blocks in Rust

Issue #2's spike let Windows' own DV codec (qdv.dll) decode in-graph, so the Firewire adapter
emits *pre-decoded* RGB frames wrapped in `PREDECODED_MAGIC` (formerly in `dv/decoder.rs`; this
change removes it)
— a deliberate, documented detour from [ADR-0002](0002-dvsource-port-emits-raw-dv-frames.md)'s
raw-DV contract, and the reason [ADR-0007](0007-preview-audio-pcm-over-ipc-web-audio.md)'s audio
decoder stayed a synthetic-fixture reader rather than a real one. Issue #27 ("Approach B, full
migration") retires both detours: the Firewire adapter goes back to emitting raw DV, and a real
DV25 decoder — video and audio — moves into Rust behind the existing seams.

## Capture: DV device straight to a SampleGrabber, no DV Splitter, no DV Video Decoder

The DirectShow graph becomes `DV device ─▶ SampleGrabber(MEDIATYPE_Interleaved /
MEDIASUBTYPE_dvsd) ─▶ Null Renderer`. Nothing pulls the DV Splitter or DV Video Decoder filters
into the graph, so nothing decodes in-graph. Each grabbed sample is one complete DV frame (144 000
bytes PAL, 120 000 bytes NTSC), emitted as a raw `DvFrame` exactly as ADR-0002 specified before the
spike's detour. `firewire.rs`'s threading model (all COM on one dedicated worker thread) and
`next_signal`'s no-signal reporting (ADR-0006) are unchanged — only what rides through the grabber
changes.

## Decoding moves behind `DvDecoder` and `DvAudioDecoder`, in Rust

A full DV25 video decoder (VLC + IDCT, PAL 4:2:0 / NTSC 4:1:1) replaces `MinimalDvDecoder` behind
`DvDecoder`, and a real DV audio decoder (AAUX parsing, 16-bit and 12-bit non-linear PCM modes,
48/44.1/32 kHz resampled to the pipeline's fixed 48 kHz stereo i16) replaces `MinimalDvAudioDecoder`
behind `DvAudioDecoder` — the seams both ADRs already reserved for exactly this. `PREDECODED_MAGIC`
is retired entirely: nothing produces it and nothing consumes it.

The wired decoders dispatch on the payload, not the source: a frame carrying the synthetic
fixture's magic still decodes via the minimal synthetic readers, so the mock's behavior is
unchanged; anything else — real DV, dropouts, garbage — takes the real DIF path. One decoder pair
serves both the mock and the real adapter, matching ADR-0002's original premise that decoding is a
shared stage above the port, not something either source implements itself.

## Why not decode off-graph on Windows, or add a second grabber pin

- **A second, audio-only grabber pin on the still-decoding graph** keeps two capture paths (the
  decoded video pin and the new raw-audio pin) in sync with each other, which deepens the spike
  instead of retiring it — rejected.
- **Decoding via Windows codecs off-graph** (e.g. calling qdv.dll directly outside DirectShow)
  keeps a Windows-only decode dependency that the mock and CI can't exercise, and does nothing for
  the raw DV that cassette metadata (ADR-0002) and recording (ADR-0004) already need regardless —
  rejected.

## Testing: reference-encoder fixtures stand in for real tape until issue #27's human subtasks

A full DIF decoder is provable before a single real-tape capture exists: `src-tauri/fixtures/`
checks in DV frames produced by ffmpeg's independent IEC 61834 encoder
(`generate-reference.sh`), plus ffmpeg's own decode of each as a JPEG (video) or PCM (audio)
oracle. Asserting our decoders against those oracles exercises the full VLC/IDCT and AAUX paths
against a spec-compliant implementation that isn't ours, closing most of the gap a synthetic
fixture can't. Real-tape fixtures and the Windows hardware acceptance pass are issue #27's
subtasks 3 and 6 respectively, and remain the maker's on-rig work — this ADR covers the decoders
and capture path, not their hardware sign-off.

## Consequences

- An in-Rust DV25 video decoder is a large, table-heavy component (VLC tables, IDCT, 4:2:0/4:1:1
  chroma handling for two standards); the reference-encoder oracle fixtures are what keep it
  honest before real tape is available.
- Raw DV capture on Windows is compile-covered in CI — a windows-latest job builds
  `--features firewire-source` — but not hardware-tested until issue #27 subtask 6; the adapter
  code path itself has no automated coverage beyond compiling.
- The PCM/JPEG oracle fixtures add roughly 3 MB to the repository.
- Preview CPU cost moves from qdv.dll to our decoder: DV25 decode that Windows' codec did for free
  is now this process's work, on every preview frame.
- `MinimalDvAudioDecoder`'s tone-descriptor reader survives, but demoted to exactly what
  ADR-0007 already scoped it as — the synthetic fixture's matched reader — not a stopgap for real
  audio.
