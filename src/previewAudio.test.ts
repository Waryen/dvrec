import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  audioPlaybackSupported,
  peakLevels,
  PreviewAudioPlayer,
  SILENT_LEVELS,
} from "./previewAudio";

describe("peakLevels", () => {
  it("reports each channel's peak independently, normalized to 0–1", () => {
    // Interleaved L, R: left peaks at half scale, right at quarter scale.
    const samples = new Int16Array([16384, 8192, -16384, -8192]);

    expect(peakLevels(samples)).toEqual({ left: 0.5, right: 0.25 });
  });

  it("reads silence as no level", () => {
    expect(peakLevels(new Int16Array([0, 0, 0, 0]))).toEqual(SILENT_LEVELS);
  });

  it("reaches full scale at the i16 peak", () => {
    expect(peakLevels(new Int16Array([32768, 32768])).left).toBe(1);
  });
});

// A minimal Web Audio stand-in: records scheduled sources and the gain so the
// player's scheduling and mute behavior can be asserted without real hardware.
class FakeParam {
  value = 1;
}
class FakeGain {
  gain = new FakeParam();
  connect = vi.fn();
}
class FakeBufferSource {
  buffer: unknown = null;
  connect = vi.fn();
  start = vi.fn();
}
class FakeAudioBuffer {
  private data: Float32Array[];
  constructor(
    readonly numberOfChannels: number,
    readonly length: number,
    readonly sampleRate: number,
  ) {
    this.data = Array.from(
      { length: numberOfChannels },
      () => new Float32Array(length),
    );
  }
  get duration() {
    return this.length / this.sampleRate;
  }
  getChannelData(channel: number) {
    return this.data[channel];
  }
}
class FakeAudioContext {
  state = "suspended";
  currentTime = 0;
  destination = {};
  gain = new FakeGain();
  sources: FakeBufferSource[] = [];
  resume = vi.fn(async () => {
    this.state = "running";
  });
  close = vi.fn(async () => {});
  createGain() {
    return this.gain;
  }
  createBufferSource() {
    const source = new FakeBufferSource();
    this.sources.push(source);
    return source;
  }
  createBuffer(channels: number, length: number, rate: number) {
    return new FakeAudioBuffer(channels, length, rate);
  }
}

describe("PreviewAudioPlayer", () => {
  let context: FakeAudioContext;

  beforeEach(() => {
    context = new FakeAudioContext();
    // The player picks up whichever AudioContext the window exposes.
    (window as unknown as { AudioContext: unknown }).AudioContext = vi.fn(
      () => context,
    );
  });

  afterEach(() => {
    delete (window as unknown as { AudioContext?: unknown }).AudioContext;
  });

  function stereoPcm(frames: number): ArrayBuffer {
    return new Int16Array(frames * 2).fill(1000).buffer;
  }

  it("reports playback as supported when an AudioContext exists", () => {
    expect(audioPlaybackSupported()).toBe(true);
  });

  it("schedules successive chunks back-to-back for gapless playback", () => {
    const player = new PreviewAudioPlayer();

    player.enqueue(stereoPcm(48000)); // exactly one second of audio
    player.enqueue(stereoPcm(48000));

    expect(context.sources).toHaveLength(2);
    expect(context.sources[0].start).toHaveBeenCalledWith(0);
    // The second chunk starts where the first ends — no gap, no overlap.
    expect(context.sources[1].start).toHaveBeenCalledWith(1);
  });

  it("never schedules in the past once the clock has advanced", () => {
    const player = new PreviewAudioPlayer();
    context.currentTime = 5; // playback fell behind (a dropout stretch)

    player.enqueue(stereoPcm(48000));

    expect(context.sources[0].start).toHaveBeenCalledWith(5);
  });

  it("resume restarts the context and drops any stale schedule", async () => {
    const player = new PreviewAudioPlayer();
    player.enqueue(stereoPcm(48000)); // advances the schedule to t=1

    await player.resume();
    context.currentTime = 0;
    player.enqueue(stereoPcm(48000));

    expect(context.resume).toHaveBeenCalled();
    // After a resume the schedule is fresh: the next chunk starts at "now".
    expect(context.sources[1].start).toHaveBeenCalledWith(0);
  });

  it("mutes and unmutes via the gain node", () => {
    const player = new PreviewAudioPlayer();

    player.setMuted(true);
    expect(context.gain.gain.value).toBe(0);

    player.setMuted(false);
    expect(context.gain.gain.value).toBe(1);
  });
});
