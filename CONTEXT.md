# dvrec

dvrec digitizes Mini DV / DV cassettes on Windows: it captures the live DV stream
from a camcorder over Firewire, previews it, and records it to MP4.

## Language

**DV source**:
The backend abstraction (port) over a connected DV device. Emits raw DV frames,
accepts transport commands, and exposes cassette metadata. A real Firewire adapter
and a file-replay mock sit behind it.
_Avoid_: device, camera, capture device — when you mean the abstraction.

**DV frame**:
One DV-encoded video frame as raw DIF blocks (~144 KB for PAL), as emitted by a
DV source before decoding.
_Avoid_: raw frame, sample.

**Capture**:
Acquiring the live DV stream from the device into the app. Feeds both preview and
recording; it is not the same as writing a file.
_Avoid_: grab, acquire (as nouns).

**Preview**:
Real-time on-screen rendering of the decoded DV stream, available before and during
recording, used to verify signal quality.
_Avoid_: monitor; playback (playback refers to the tape transport, not the screen).

**Recording**:
Encoding the captured stream to a local MP4 file.
_Avoid_: export, save, capture (capture is acquisition, not file output).

**Cassette metadata**:
Facts recorded on the tape itself — notably the original recording date and time —
read from the DV stream and embeddable into the output file.
_Avoid_: tape info, EXIF.

**Transport control**:
Driving the camcorder's tape mechanism over AV/C — play, pause, stop, fast-forward,
rewind.
_Avoid_: deck control, playback control.
