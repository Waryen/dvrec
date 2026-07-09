#!/usr/bin/env bash
# Regenerates the reference-*.{dv,jpg,pcm} fixtures in this directory.
#
# These are *reference-encoder* fixtures: spec-compliant DV frames produced by
# ffmpeg's IEC 61834 DV encoder (dvvideo + PCM audio), used to test the DIF
# video/audio decoders against an independent implementation of the standard
# (issue #27). They complement — not replace — the real-tape captures of
# issue #27 subtask 3, and the synthetic fixture (synthetic-pal.dv), which
# carries the simplified mock payload rather than real DV.
#
# The .jpg oracles are ffmpeg's own decode of the matching .dv frame; the
# .pcm oracles are ffmpeg's decode of the audio (interleaved stereo s16le).
# Requires ffmpeg (tested with 6.1).
set -euo pipefail
cd "$(dirname "$0")"

FF="ffmpeg -y -hide_banner -loglevel error"

# One PAL frame is 1/25 s, one NTSC frame is 1001/30000 s.
pal() { # $1 out.dv, $2 video lavfi (without size/rate), $3 frames, $4 sample rate
  $FF -f lavfi -i "$2size=720x576:rate=25" \
      -f lavfi -i "sine=frequency=1000:sample_rate=$4" \
      -t "$(awk "BEGIN{print $3/25}")" \
      -c:v dvvideo -pix_fmt yuv420p -c:a pcm_s16le -ar "$4" -ac 2 -f dv "$1"
}
ntsc() { # $1 out.dv, $2 video lavfi (without size/rate), $3 frames
  $FF -f lavfi -i "$2size=720x480:rate=30000/1001" \
      -f lavfi -i "sine=frequency=1000:sample_rate=48000" \
      -t "$(awk "BEGIN{print $3*1001/30000}")" \
      -c:v dvvideo -pix_fmt yuv411p -c:a pcm_s16le -ar 48000 -ac 2 -f dv "$1"
}

# Interlaced fixtures (issue #29): `tinterlace=interleave_top` weaves pairs of
# field-rate frames into one full interlaced frame with genuine inter-field
# motion, and `-flags +ildct` lets ffmpeg's dvvideo encoder actually pick the
# field-interleaved "248" (dct_mode=1) DCT for blocks whose two fields
# differ. DV encoding is intra-only, so a 1-frame clip's frame 0 is bit-for-
# bit whatever a longer clip's frame 0 would be — trimming to 1 frame loses
# no coverage. PAL feeds a 50 fields/s source (halved to 25 frame/s by
# tinterlace); NTSC feeds 60000/1001 (halved to 30000/1001).
pal_interlaced() { # $1 out.dv, $2 frames, $3 sample rate
  $FF -f lavfi -i "testsrc2=size=720x576:rate=50,tinterlace=interleave_top" \
      -f lavfi -i "sine=frequency=1000:sample_rate=$3" \
      -t "$(awk "BEGIN{print $2/25}")" \
      -flags +ildct -c:v dvvideo -pix_fmt yuv420p -c:a pcm_s16le -ar "$3" -ac 2 -f dv "$1"
}
ntsc_interlaced() { # $1 out.dv, $2 frames
  $FF -f lavfi -i "testsrc2=size=720x480:rate=60000/1001,tinterlace=interleave_top" \
      -f lavfi -i "sine=frequency=1000:sample_rate=48000" \
      -t "$(awk "BEGIN{print $2*1001/30000}")" \
      -flags +ildct -c:v dvvideo -pix_fmt yuv411p -c:a pcm_s16le -ar 48000 -ac 2 -f dv "$1"
}

# Progressive motion + light noise: regression coverage for the (already
# correct) non-interlaced 88 DCT path under real inter-frame movement.
pal_motion() { # $1 out.dv, $2 frames, $3 sample rate
  $FF -f lavfi -i "testsrc2=size=720x576:rate=25,noise=alls=20:allf=t+u" \
      -f lavfi -i "sine=frequency=1000:sample_rate=$3" \
      -t "$(awk "BEGIN{print $2/25}")" \
      -c:v dvvideo -pix_fmt yuv420p -c:a pcm_s16le -ar "$3" -ac 2 -f dv "$1"
}

# Heavy noise: full quant/VLC stress (near-worst-case coefficient spread),
# regression coverage for the VLC/dequant path under those conditions.
pal_heavynoise() { # $1 out.dv, $2 frames, $3 sample rate
  $FF -f lavfi -i "color=gray:size=720x576:rate=25,noise=alls=50:allf=t+u" \
      -f lavfi -i "sine=frequency=1000:sample_rate=$3" \
      -t "$(awk "BEGIN{print $2/25}")" \
      -c:v dvvideo -pix_fmt yuv420p -c:a pcm_s16le -ar "$3" -ac 2 -f dv "$1"
}

# Solid colors: near-lossless DV frames for pixel-level video assertions.
pal reference-pal-red.dv   color=red: 1 48000
pal reference-pal-green.dv color=green: 1 48000
pal reference-pal-blue.dv  color=blue: 1 48000
pal reference-pal-white.dv color=white: 1 48000
ntsc reference-ntsc-blue.dv color=blue: 1
ntsc reference-ntsc-white.dv color=white: 1

# Detailed frames (test pattern: bars, gradients, text) exercising the full
# VLC/DCT path, with ffmpeg's own decode as the oracle.
pal reference-pal-testsrc.dv testsrc= 1 48000
ntsc reference-ntsc-testsrc.dv testsrc= 1
$FF -f dv -i reference-pal-testsrc.dv  -frames:v 1 -q:v 2 reference-pal-testsrc.jpg
$FF -f dv -i reference-ntsc-testsrc.dv -frames:v 1 -q:v 2 reference-ntsc-testsrc.jpg

# Interlaced (dct_mode=1 "248" DCT) + motion/heavy-noise regression fixtures
# (issue #29), again with ffmpeg's own decode as the oracle.
pal_interlaced reference-pal-interlaced.dv 1 48000
ntsc_interlaced reference-ntsc-interlaced.dv 1
pal_motion reference-pal-motion.dv 1 48000
pal_heavynoise reference-pal-heavynoise.dv 1 48000
$FF -f dv -i reference-pal-interlaced.dv  -frames:v 1 -q:v 2 reference-pal-interlaced.jpg
$FF -f dv -i reference-ntsc-interlaced.dv -frames:v 1 -q:v 2 reference-ntsc-interlaced.jpg
$FF -f dv -i reference-pal-motion.dv      -frames:v 1 -q:v 2 reference-pal-motion.jpg
$FF -f dv -i reference-pal-heavynoise.dv  -frames:v 1 -q:v 2 reference-pal-heavynoise.jpg

# Audio fixtures: a 1 kHz sine across several frames, with ffmpeg's decoded
# PCM as the oracle (interleaved stereo s16le, one file per .dv).
pal reference-pal-tone1k-48k.dv  color=gray: 4 48000
ntsc reference-ntsc-tone1k-48k.dv color=gray: 4
pal reference-pal-tone1k-44k1.dv color=gray: 3 44100
pal reference-pal-tone1k-32k.dv  color=gray: 3 32000
for f in reference-pal-tone1k-48k reference-ntsc-tone1k-48k; do
  $FF -f dv -i "$f.dv" -vn -f s16le -c:a pcm_s16le "$f.pcm"
done

ls -la reference-*
