// Preview audio playback + metering (ADR-0007). The backend pushes one video
// frame's worth of interleaved-stereo PCM (little-endian i16 @ 48 kHz) over an
// IPC Channel alongside each JPEG frame. The webview plays it — scheduling each
// chunk contiguously on the AudioContext clock so it stays gapless and paced
// with the video — and reads L/R peak levels off the same PCM for the meters.

export const AUDIO_SAMPLE_RATE = 48_000;
const AUDIO_CHANNELS = 2;
// i16 samples span -32768..32767; normalize magnitudes against full scale.
const INT16_FULL_SCALE = 32_768;

export interface AudioLevels {
  /** Peak of the left channel this chunk, 0.0 – 1.0. */
  left: number;
  /** Peak of the right channel this chunk, 0.0 – 1.0. */
  right: number;
}

export const SILENT_LEVELS: AudioLevels = { left: 0, right: 0 };

/**
 * Peak absolute amplitude per channel from interleaved-stereo i16 PCM,
 * normalized to 0.0 – 1.0. Pure: the meters read it without touching audio
 * hardware, so metering works even where Web Audio is unavailable (e.g. tests).
 */
export function peakLevels(samples: Int16Array): AudioLevels {
  let left = 0;
  let right = 0;
  for (let i = 0; i + 1 < samples.length; i += AUDIO_CHANNELS) {
    left = Math.max(left, Math.abs(samples[i]));
    right = Math.max(right, Math.abs(samples[i + 1]));
  }
  return { left: left / INT16_FULL_SCALE, right: right / INT16_FULL_SCALE };
}

type AudioContextCtor = typeof AudioContext;

function audioContextCtor(): AudioContextCtor | null {
  if (typeof window === "undefined") return null;
  return (
    window.AudioContext ??
    (window as unknown as { webkitAudioContext?: AudioContextCtor })
      .webkitAudioContext ??
    null
  );
}

/** Whether this webview can play audio; false disables playback (meters still work). */
export function audioPlaybackSupported(): boolean {
  return audioContextCtor() !== null;
}

/**
 * Plays the preview's PCM chunks through Web Audio. One player (one
 * AudioContext) is reused across preview sessions: each chunk is scheduled to
 * start where the previous one ended, so playback is gapless and — because the
 * chunks arrive at real-time frame rate — stays aligned with the video without
 * a shared clock. Mute is a gain node; the meters, driven off the raw PCM,
 * keep showing the incoming signal regardless.
 */
export class PreviewAudioPlayer {
  private readonly ctx: AudioContext;
  private readonly gain: GainNode;
  // When the next scheduled chunk should start, on the AudioContext clock.
  private nextStartTime = 0;

  constructor() {
    const Ctor = audioContextCtor();
    if (!Ctor) throw new Error("Web Audio is not available in this environment");
    this.ctx = new Ctor({ sampleRate: AUDIO_SAMPLE_RATE });
    this.gain = this.ctx.createGain();
    this.gain.connect(this.ctx.destination);
  }

  /**
   * Resume the context — browsers start it suspended until a user gesture, and
   * the Start-preview click qualifies — and clear any stale schedule so audio
   * begins at "now" rather than replaying a backlog.
   */
  async resume(): Promise<void> {
    this.reset();
    if (this.ctx.state === "suspended") await this.ctx.resume();
  }

  /** Schedule one PCM chunk to play gaplessly after the previously queued one. */
  enqueue(pcm: ArrayBuffer): void {
    const samples = new Int16Array(pcm);
    const frames = Math.floor(samples.length / AUDIO_CHANNELS);
    if (frames === 0) return;

    const buffer = this.ctx.createBuffer(AUDIO_CHANNELS, frames, AUDIO_SAMPLE_RATE);
    const left = buffer.getChannelData(0);
    const right = buffer.getChannelData(1);
    for (let i = 0; i < frames; i++) {
      left[i] = samples[i * AUDIO_CHANNELS] / INT16_FULL_SCALE;
      right[i] = samples[i * AUDIO_CHANNELS + 1] / INT16_FULL_SCALE;
    }

    const source = this.ctx.createBufferSource();
    source.buffer = buffer;
    source.connect(this.gain);
    // Never schedule in the past: if we've fallen behind (a dropout stretch, a
    // slow arrival), start at "now" so audio latency can't grow unbounded
    // behind the video.
    const startAt = Math.max(this.nextStartTime, this.ctx.currentTime);
    source.start(startAt);
    this.nextStartTime = startAt + buffer.duration;
  }

  /** Silence output (mute) or restore it, without disturbing the meters. */
  setMuted(muted: boolean): void {
    this.gain.gain.value = muted ? 0 : 1;
  }

  /** Drop the schedule so the next chunk starts fresh (signal loss, stop). */
  reset(): void {
    this.nextStartTime = 0;
  }

  /** Release the AudioContext (component unmount). */
  async close(): Promise<void> {
    await this.ctx.close();
  }
}
