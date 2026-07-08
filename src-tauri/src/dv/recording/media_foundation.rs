//! The production recording sink: H.264 + AAC muxed to MP4 through Media
//! Foundation's Sink Writer (ADR-0004), Windows-only. The MF H.264 encoder MFT
//! ships with Windows and is royalty-clean, so recording needs no bundled
//! codec (libx264 was rejected — GPL, ADR-0004).
//!
//! ## Threading
//!
//! All MF work lives on one dedicated worker thread that owns every COM object
//! for the recording's lifetime; [`MediaFoundationSink`] is a `Send` handle
//! that posts begin/write/finish over a channel and waits for the reply. This
//! mirrors the Firewire adapter's isolation ([`crate::dv::firewire`]) and
//! matters for two reasons: MF interface pointers stay on their home thread
//! (so cross-thread calls from the preview stream *and* the `stop_recording`
//! command thread are serialized safely), and COM/`MFStartup` are initialized
//! on this worker — never on the main thread, which tao's window creation
//! requires to stay out of the MTA.
//!
//! ## Pixel format
//!
//! The pipeline's [`RgbImage`] is top-down RGB8. MF wants BGRA for
//! `MFVideoFormat_RGB32`, so each frame is repacked R,G,B → B,G,R,255 and the
//! input type declares a positive `MF_MT_DEFAULT_STRIDE` to mark it top-down.
//! The Sink Writer inserts a converter to feed the encoder's NV12 input.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::PCWSTR;
use windows::core::GUID;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL, MFShutdown, MFStartup,
    MFAudioFormat_AAC, MFAudioFormat_PCM, MFMediaType_Audio, MFMediaType_Video, MFVideoFormat_H264,
    MFVideoFormat_RGB32, MFVideoInterlace_Progressive, MFSTARTUP_FULL, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use super::super::audio::{AudioFrame, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE};
use super::super::decoder::RgbImage;
use super::super::VideoStandard;
use super::RecordingSink;

/// MF SDK version passed to `MFStartup`: `(MF_SDK_VERSION << 16) | MF_API_VERSION`.
const MF_VERSION: u32 = 0x0002_0070;

/// Target video bitrate. DV25 is ~25 Mbps on tape; 8 Mbps H.264 preserves the
/// visible detail of a 720×576/480 frame comfortably.
const VIDEO_BITRATE: u32 = 8_000_000;

/// One 100-nanosecond tick — MF's time unit — as a nanosecond count.
const HNS_PER_SECOND: i64 = 10_000_000;

/// Bytes per stereo PCM sample-frame (2 channels × 16-bit).
const PCM_BLOCK_ALIGN: u32 = (AUDIO_CHANNELS as u32) * 2;

/// Work posted to the MF worker thread; each carries a reply channel.
enum Command {
    Begin {
        path: PathBuf,
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        reply: mpsc::Sender<Result<(), String>>,
    },
    WriteVideo {
        bgra: Vec<u8>,
        time_hns: i64,
        reply: mpsc::Sender<Result<(), String>>,
    },
    WriteAudio {
        pcm: Vec<u8>,
        time_hns: i64,
        reply: mpsc::Sender<Result<(), String>>,
    },
    Finish {
        reply: mpsc::Sender<Result<(), String>>,
    },
}

/// A `Send` handle to the MF worker thread. Drops finalize best-effort.
pub struct MediaFoundationSink {
    tx: Option<mpsc::Sender<Command>>,
    join: Option<JoinHandle<()>>,
    finished: bool,
}

impl MediaFoundationSink {
    /// Spawns the worker thread. The MF Sink Writer itself is not built until
    /// [`RecordingSink::begin`], when the frame geometry is known.
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let join = thread::Builder::new()
            .name("dv-recording-mf".into())
            .spawn(move || worker(rx))
            .expect("the recording MF worker thread must spawn");
        MediaFoundationSink {
            tx: Some(tx),
            join: Some(join),
            finished: false,
        }
    }

    /// Posts a command and waits for its reply. A dead worker (its thread
    /// panicked) surfaces as an error rather than a hang.
    fn round_trip(
        &self,
        build: impl FnOnce(mpsc::Sender<Result<(), String>>) -> Command,
    ) -> Result<(), String> {
        let (reply, response) = mpsc::channel();
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| "recording worker is gone".to_string())?;
        tx.send(build(reply))
            .map_err(|_| "recording worker stopped".to_string())?;
        response
            .recv()
            .map_err(|_| "recording worker did not reply".to_string())?
    }
}

impl RecordingSink for MediaFoundationSink {
    fn begin(
        &mut self,
        path: &Path,
        image: &RgbImage,
        standard: VideoStandard,
    ) -> Result<(), String> {
        let (fps_num, fps_den) = frame_rate(standard);
        let path = path.to_path_buf();
        let width = image.width as u32;
        let height = image.height as u32;
        self.round_trip(|reply| Command::Begin {
            path,
            width,
            height,
            fps_num,
            fps_den,
            reply,
        })
    }

    fn write_video(&mut self, image: &RgbImage, timestamp: Duration) -> Result<(), String> {
        let bgra = rgb_to_bgra(image);
        let time_hns = duration_to_hns(timestamp);
        self.round_trip(|reply| Command::WriteVideo {
            bgra,
            time_hns,
            reply,
        })
    }

    fn write_audio(&mut self, audio: &AudioFrame, timestamp: Duration) -> Result<(), String> {
        let pcm = audio.to_le_bytes();
        let time_hns = duration_to_hns(timestamp);
        self.round_trip(|reply| Command::WriteAudio {
            pcm,
            time_hns,
            reply,
        })
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let result = self.round_trip(|reply| Command::Finish { reply });
        // The worker exits after finishing; drop the sender and join so the
        // thread is reaped here rather than lingering.
        self.tx = None;
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        result
    }
}

impl Drop for MediaFoundationSink {
    fn drop(&mut self) {
        // Finalize whatever was written if the caller never did, so a dropped
        // recorder still closes its file rather than truncating it.
        if !self.finished {
            let _ = self.finish();
        }
    }
}

/// PAL is 25 fps; NTSC is 30000/1001 fps — the exact ratios MF wants for the
/// output frame rate.
fn frame_rate(standard: VideoStandard) -> (u32, u32) {
    match standard {
        VideoStandard::Pal => (25, 1),
        VideoStandard::Ntsc => (30_000, 1_001),
    }
}

/// Repacks top-down RGB8 into top-down BGRA for `MFVideoFormat_RGB32`. The
/// destination is sized once and filled through paired `chunks_exact` /
/// `chunks_exact_mut` iterators (fixed-width, no bounds checks in the body, no
/// per-pixel `push`), so the swap-and-pad vectorizes instead of reallocating and
/// branching per pixel.
fn rgb_to_bgra(image: &RgbImage) -> Vec<u8> {
    let mut bgra = vec![0u8; image.width * image.height * 4];
    for (rgb, out) in image
        .pixels
        .chunks_exact(3)
        .zip(bgra.chunks_exact_mut(4))
    {
        out[0] = rgb[2];
        out[1] = rgb[1];
        out[2] = rgb[0];
        out[3] = 0xFF;
    }
    bgra
}

/// A `Duration` from the recording start as MF's 100-ns sample time.
fn duration_to_hns(duration: Duration) -> i64 {
    (duration.as_nanos() / 100) as i64
}

/// Sets a packed size attribute (e.g. `MF_MT_FRAME_SIZE`): high 32 bits width,
/// low 32 bits height — the layout `MFSetAttributeSize` produces, which
/// windows-rs 0.58 does not expose as a function.
unsafe fn set_size(mt: &IMFMediaType, key: *const GUID, width: u32, height: u32) -> windows::core::Result<()> {
    mt.SetUINT64(key, ((width as u64) << 32) | height as u64)
}

/// Sets a packed ratio attribute (e.g. `MF_MT_FRAME_RATE`): high 32 bits
/// numerator, low 32 bits denominator — the `MFSetAttributeRatio` layout.
unsafe fn set_ratio(mt: &IMFMediaType, key: *const GUID, numerator: u32, denominator: u32) -> windows::core::Result<()> {
    mt.SetUINT64(key, ((numerator as u64) << 32) | denominator as u64)
}

/// The MF worker: joins the MTA, starts MF, then owns the Sink Writer built on
/// the first `Begin`. Runs until `Finish` (or the handle drops), then tears MF
/// down on the same thread that set it up.
fn worker(rx: mpsc::Receiver<Command>) {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mf_started = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.is_ok();

    let mut writer: Option<Writer> = None;
    while let Ok(command) = rx.recv() {
        match command {
            Command::Begin {
                path,
                width,
                height,
                fps_num,
                fps_den,
                reply,
            } => {
                let result = if !mf_started {
                    Err("Media Foundation failed to start".to_string())
                } else {
                    match Writer::open(&path, width, height, fps_num, fps_den) {
                        Ok(built) => {
                            writer = Some(built);
                            Ok(())
                        }
                        Err(error) => Err(error),
                    }
                };
                let _ = reply.send(result);
            }
            Command::WriteVideo {
                bgra,
                time_hns,
                reply,
            } => {
                let result = writer
                    .as_ref()
                    .ok_or_else(|| "recording was not begun".to_string())
                    .and_then(|w| w.write_video(&bgra, time_hns));
                let _ = reply.send(result);
            }
            Command::WriteAudio {
                pcm,
                time_hns,
                reply,
            } => {
                let result = writer
                    .as_ref()
                    .ok_or_else(|| "recording was not begun".to_string())
                    .and_then(|w| w.write_audio(&pcm, time_hns));
                let _ = reply.send(result);
            }
            Command::Finish { reply } => {
                let result = match writer.take() {
                    Some(w) => w.finalize(),
                    None => Ok(()),
                };
                let _ = reply.send(result);
                break;
            }
        }
    }

    unsafe {
        if mf_started {
            let _ = MFShutdown();
        }
        if com.is_ok() {
            CoUninitialize();
        }
    }
}

/// The running Sink Writer over one MP4 file: an H.264 video stream and an AAC
/// audio stream, both fed by the recording. Lives on the worker thread only.
struct Writer {
    writer: IMFSinkWriter,
    video_stream: u32,
    audio_stream: u32,
    video_duration_hns: i64,
}

impl Writer {
    fn open(
        path: &Path,
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
    ) -> Result<Writer, String> {
        unsafe { Self::open_inner(path, width, height, fps_num, fps_den) }
            .map_err(|error| format!("failed to open MP4 sink: {error}"))
    }

    unsafe fn open_inner(
        path: &Path,
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
    ) -> windows::core::Result<Writer> {
        let mut url: Vec<u16> = path.as_os_str().encode_wide().collect();
        url.push(0);
        let writer: IMFSinkWriter =
            MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, None)?;

        // --- Video: H.264 output, RGB32 (BGRA) input. ---
        let video_out = MFCreateMediaType()?;
        video_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        video_out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        video_out.SetUINT32(&MF_MT_AVG_BITRATE, VIDEO_BITRATE)?;
        video_out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        set_size(&video_out, &MF_MT_FRAME_SIZE, width, height)?;
        set_ratio(&video_out, &MF_MT_FRAME_RATE, fps_num, fps_den)?;
        set_ratio(&video_out, &MF_MT_PIXEL_ASPECT_RATIO, 1, 1)?;
        let video_stream = writer.AddStream(&video_out)?;

        let video_in = MFCreateMediaType()?;
        video_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        video_in.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        video_in.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        // A positive stride marks the RGB frame top-down (our pixel order).
        video_in.SetUINT32(&MF_MT_DEFAULT_STRIDE, width * 4)?;
        set_size(&video_in, &MF_MT_FRAME_SIZE, width, height)?;
        set_ratio(&video_in, &MF_MT_FRAME_RATE, fps_num, fps_den)?;
        set_ratio(&video_in, &MF_MT_PIXEL_ASPECT_RATIO, 1, 1)?;
        writer.SetInputMediaType(video_stream, &video_in, None)?;

        // --- Audio: AAC output, 48 kHz stereo 16-bit PCM input. ---
        let audio_out = MFCreateMediaType()?;
        audio_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        audio_out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        audio_out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        audio_out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
        audio_out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)?;
        // 16000 bytes/s ≈ 128 kbps AAC, a standard rate the encoder accepts.
        audio_out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16_000)?;
        audio_out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        let audio_stream = writer.AddStream(&audio_out)?;

        let audio_in = MFCreateMediaType()?;
        audio_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        audio_in.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, PCM_BLOCK_ALIGN)?;
        audio_in.SetUINT32(
            &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
            AUDIO_SAMPLE_RATE * PCM_BLOCK_ALIGN,
        )?;
        writer.SetInputMediaType(audio_stream, &audio_in, None)?;

        writer.BeginWriting()?;

        let video_duration_hns = HNS_PER_SECOND * fps_den as i64 / fps_num as i64;
        Ok(Writer {
            writer,
            video_stream,
            audio_stream,
            video_duration_hns,
        })
    }

    fn write_video(&self, bgra: &[u8], time_hns: i64) -> Result<(), String> {
        unsafe { self.write_sample(self.video_stream, bgra, time_hns, self.video_duration_hns) }
            .map_err(|error| format!("failed to write video frame: {error}"))
    }

    fn write_audio(&self, pcm: &[u8], time_hns: i64) -> Result<(), String> {
        let frames = (pcm.len() as i64) / PCM_BLOCK_ALIGN as i64;
        let duration_hns = HNS_PER_SECOND * frames / AUDIO_SAMPLE_RATE as i64;
        unsafe { self.write_sample(self.audio_stream, pcm, time_hns, duration_hns) }
            .map_err(|error| format!("failed to write audio frame: {error}"))
    }

    /// Wraps `bytes` in an `IMFSample` and writes it to `stream` at `time_hns`.
    unsafe fn write_sample(
        &self,
        stream: u32,
        bytes: &[u8],
        time_hns: i64,
        duration_hns: i64,
    ) -> windows::core::Result<()> {
        let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
        let mut data: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut data, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes.len() as u32)?;

        let sample: IMFSample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time_hns)?;
        sample.SetSampleDuration(duration_hns)?;
        self.writer.WriteSample(stream, &sample)?;
        Ok(())
    }

    fn finalize(self) -> Result<(), String> {
        unsafe { self.writer.Finalize() }
            .map_err(|error| format!("failed to finalize MP4: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::audio::AudioFrame;
    use crate::dv::decoder::RgbImage;

    /// Records a handful of mock frames through the *real* Media Foundation
    /// sink and asserts a playable MP4 lands on disk. Runs on Windows CI only.
    /// A missing H.264 encoder MFT surfaces as a clear failure here (not a
    /// silent skip), which is the signal we want if CI's codec set regresses.
    #[test]
    fn records_mock_frames_into_a_playable_mp4() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("mf-record-test.mp4");

        let mut sink = MediaFoundationSink::new();
        let image = RgbImage::solid(720, 576, [40, 120, 200]);
        let audio = AudioFrame::silent(VideoStandard::Pal.audio_samples_per_frame());

        sink.begin(&path, &image, VideoStandard::Pal)
            .expect("the MF H.264 encoder MFT must be available on CI");
        for index in 0..10u32 {
            let timestamp = VideoStandard::Pal.frame_interval() * index;
            sink.write_video(&image, timestamp).expect("video write");
            sink.write_audio(&audio, timestamp).expect("audio write");
        }
        sink.finish().expect("finalize");

        let bytes = std::fs::read(&path).expect("output file exists");
        assert!(!bytes.is_empty(), "the recorded MP4 must be non-empty");
        assert!(
            bytes.len() > 8 && &bytes[4..8] == b"ftyp",
            "a valid MP4 opens with an ftyp box; got {:?}",
            &bytes[..bytes.len().min(12)],
        );
    }
}
