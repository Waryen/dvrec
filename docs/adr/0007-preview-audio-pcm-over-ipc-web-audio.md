# Preview audio: PCM over an IPC Channel, played and metered in the webview

Issue #6 adds real-time audio preview: the active source's audio plays alongside the video, with
stereo L/R level meters beneath the Live Preview surface and a mute control. This ADR revises the
audio half of **ADR-0003**, the way [ADR-0005](0005-preview-frames-over-ipc-channel.md) revised its
video half.

Each DV frame's audio reaches the UI as **one frame's worth of interleaved-stereo PCM
(little-endian `i16` @ 48 kHz) pushed over a dedicated Tauri IPC `Channel`** (`InvokeResponseBody::Raw`),
emitted by the streaming loop directly after that frame's JPEG. The webview plays it through Web
Audio — scheduling each chunk to start where the previous one ended — and reads L/R peak levels off
the same PCM to drive the meters. Mute is a gain node in the webview; the meters read the incoming
PCM pre-gain, so they keep showing the signal while muted.

## Why this supersedes ADR-0003's "native audio"

ADR-0003 chose to play audio **natively in Rust (WASAPI)** straight from the DV audio pin, crossing
only L/R levels to the UI, and explicitly rejected "PCM to the webview, played via Web Audio" as a
cross-boundary A/V sync-tuning project. Two things changed that calculus:

- **ADR-0005 already moved video frame-by-frame over the IPC Channel** for a hard platform reason
  (Tauri 2.11's custom-scheme responder delivers a single finite body). With video already paced
  over IPC one frame at a time, shipping that frame's PCM on the same real-time loop keeps A/V
  aligned *by construction* — both are fed at 1× from the one source, which is exactly ADR-0003's
  alignment principle (real-time pacing, not a shared clock). The "sync-tuning project" the ADR
  feared is mooted: audio can only ever be one frame off the video it rode in with.
- **The mock is the AFK-testable core, and native WASAPI is neither.** WASAPI is Windows-only and
  needs an audio device, so it cannot run on the macOS dev host or in CI, where the whole pipeline
  otherwise runs headless against the synthetic fixture. Issue #6 requires the audio preview path
  to be covered by automated tests via the mock; a webview player fed by decoded PCM is exercised
  end-to-end without hardware, and produces real, audible output on the maker's rig for the on-rig
  acceptance check.

## How the mock carries audio

Real DV interleaves ~1/25 s (PAL) of PCM through a frame's DIF blocks. The synthetic fixture
(`dv::synth`) stands in for that with a compact **per-frame tone descriptor** — a sine frequency
and amplitude in sequence 0's header block, beside the color — that `dv::audio` renders to PCM.
Each fixture frame carries a distinct tone (frequencies are whole multiples of the 25 Hz PAL frame
rate, so frames hold integer cycles and meet click-free), so the preview's audio audibly tracks the
color animation. Frames with no synthetic tone — dropouts, pre-decoded Firewire-spike envelopes,
raw DV — decode to silence, so a preview without real audio is quiet rather than noisy.

Audio decoding is its own seam, `DvAudioDecoder`, the mirror of `DvDecoder` (ADR-0002): a
full-fidelity DV audio decoder replaces `MinimalDvAudioDecoder` behind it — extracting the real PCM
from the DIF blocks — without touching the pipeline or the transport above.

## Consequences

- **Compressed video and raw PCM cross the IPC boundary; neither is raw pixels.** PAL preview audio
  is ~192 KB/s (48 kHz × 2ch × 2B), well within the channel's capacity next to the JPEG frames.
- **A/V alignment is structural, not tuned.** Audio rides the same deadline-paced loop as video;
  the webview schedules chunks contiguously and, if it ever falls behind (a dropout stretch), starts
  the next chunk at "now" so latency can't grow unbounded behind the video.
- **The meters and mute live in the webview**, driven off the PCM, rather than as native level
  messages. This keeps metering and mute entirely in React and removes ADR-0003's separate
  levels-only channel.
- **Playback degrades gracefully** where Web Audio is unavailable: the player is skipped and the
  meters still render from the PCM.
- **Not yet verified live end-to-end on Windows** (dev host is macOS): the source → decode → PCM →
  Channel path and the webview scheduling/metering are unit-tested, but audible playback and A/V
  sync on the real rig remain the maker's on-rig check.
