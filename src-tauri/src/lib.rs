use serde::Serialize;
use std::sync::Mutex;
use std::thread;
use std::time::Instant;
use tauri::ipc::{Channel, InvokeResponseBody};

pub mod dv;

use dv::preview::{run_preview_stream, ChannelClosed, PreviewController, StreamMessage};
use dv::recording::{
    resolve_output_path, ProductionSinkFactory, RecordingOutcome, RecordingSinkFactory,
    RecordingSnapshot, RecordingStatusEvent,
};
use dv::metadata::RecordedDatetime;
use dv::sources::{SourceRegistry, SourcesSnapshot};
use dv::{TransportCommand, TransportState};

/// Holds the preview controller; its source slot is filled by selecting a
/// source through the registry.
struct PreviewState {
    controller: PreviewController,
}

/// Holds the source registry behind the scan/select commands.
struct SourcesState(Mutex<SourceRegistry>);

/// Holds the factory that builds recording sinks; injected so the production
/// Media Foundation sink (Windows-only) can be swapped for a fake in tests.
struct RecordingState {
    factory: Box<dyn RecordingSinkFactory>,
}

/// Rescans for DV sources and returns the detected list plus the active
/// selection (the registry reconciles both — see `SourceRegistry::scan`).
#[tauri::command]
fn scan_dv_sources(state: tauri::State<'_, SourcesState>) -> SourcesSnapshot {
    state.0.lock().expect("source registry poisoned").scan()
}

/// Makes the source with the given id active; a running preview switches to
/// it on the next frame.
#[tauri::command]
fn select_dv_source(
    id: String,
    state: tauri::State<'_, SourcesState>,
) -> Result<SourcesSnapshot, String> {
    state
        .0
        .lock()
        .expect("source registry poisoned")
        .select(&id)
        .map_err(|error| error.to_string())
}

/// Starts preview: streams JPEG frames to the UI over `on_frame` at the
/// source standard's frame rate (deadline-paced, so encode/send cost doesn't
/// accumulate as lag), the matching interleaved-stereo PCM over `on_audio`
/// alongside each frame (ADR-0007), and status transitions — geometry, signal
/// loss, teardown — over `on_status`, until `stop_preview` or a channel closes.
/// Frames cross as compact JPEGs, not raw pixels (ADR-0005); audio as raw
/// little-endian i16 PCM the webview plays and meters.
#[tauri::command]
fn start_preview(
    on_frame: Channel,
    on_audio: Channel,
    on_status: Channel,
    state: tauri::State<'_, PreviewState>,
) -> Result<(), String> {
    let controller = state.controller.clone();
    if !controller.has_source() {
        return Err("no DV source selected — scan for sources and select one".into());
    }

    // `begin` admits exactly one streaming thread; a second start while
    // running is a no-op rather than a second producer.
    let Some(ticket) = controller.begin() else {
        return Ok(());
    };

    thread::spawn(move || {
        run_preview_stream(
            &controller,
            &ticket,
            |message| {
                let sent = match message {
                    StreamMessage::Frame(jpeg) => on_frame.send(InvokeResponseBody::Raw(jpeg)),
                    StreamMessage::Audio(pcm) => on_audio.send(InvokeResponseBody::Raw(pcm)),
                    StreamMessage::Status(status) => on_status.send(InvokeResponseBody::Json(
                        serde_json::to_string(&status)
                            .expect("preview status serialization cannot fail"),
                    )),
                };
                sent.map_err(|_| ChannelClosed)
            },
            thread::sleep,
            Instant::now,
        );
    });
    Ok(())
}

/// Stops preview; the streaming thread observes the flag and tears down. Any
/// recording riding on the stream is finalized by the loop as it exits.
#[tauri::command]
fn stop_preview(state: tauri::State<'_, PreviewState>) {
    state.controller.stop();
}

/// Starts recording the captured stream to an MP4 file (issue #8). Validates
/// the destination (folder must exist and be writable; name must be legal and
/// not already taken — no overwrite), builds a sink, and attaches it to the
/// running preview, which tees each decoded frame into it (ADR-0004, one decode
/// two consumers). Recording requires a running preview: it rides on the frames
/// the preview is already pulling, so `start_preview` must have been called.
/// `on_status` carries the `recording` / `stopped` / `error` transitions; the
/// `recording` event is emitted synchronously on success.
#[tauri::command]
fn start_recording(
    destination_folder: String,
    file_name: String,
    on_status: Channel<RecordingStatusEvent>,
    preview: tauri::State<'_, PreviewState>,
    recording: tauri::State<'_, RecordingState>,
) -> Result<(), String> {
    // `resolve_output_path` claims the file eagerly (create_new), which reserves
    // the name against the sink's lazy first-frame open. If we then fail to
    // build or attach the sink, remove that placeholder so a failed start
    // doesn't leave an orphaned empty file behind.
    let path = resolve_output_path(&destination_folder, &file_name)?;
    let attached = (|| {
        let sink = recording.factory.create_sink()?;
        let emit = move |event: RecordingStatusEvent| {
            // A closed status channel just means the UI went away; the recording
            // itself is unaffected and still finalizes on stop/teardown.
            let _ = on_status.send(event);
        };
        preview
            .controller
            .attach_recording(sink, path.clone(), Box::new(emit))
    })();
    if attached.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    attached
}

/// Stops the in-progress recording and finalizes the file, returning where it
/// landed. Errors when nothing is recording. A `stopped` status is emitted on
/// the recording's status channel as it finalizes.
#[tauri::command]
fn stop_recording(preview: tauri::State<'_, PreviewState>) -> Result<RecordingOutcome, String> {
    preview.controller.stop_recording()
}

/// Reports whether a recording is in progress (and to where), so the UI can
/// render the right state on load.
#[tauri::command]
fn recording_state(preview: tauri::State<'_, PreviewState>) -> RecordingSnapshot {
    preview.controller.recording_snapshot()
}

/// Pauses the in-progress recording (issue #9): the pipeline keeps decoding
/// and streaming to the preview as usual, but frames stop landing in the
/// output file until `resume_recording` — paused wall-clock time is excluded
/// from the file with no gap or overlap at the seam. Errors when nothing is
/// recording, or the recording is already paused. A `paused` status is
/// emitted on the recording's status channel.
#[tauri::command]
fn pause_recording(preview: tauri::State<'_, PreviewState>) -> Result<(), String> {
    preview.controller.pause_recording()
}

/// Resumes a paused recording (issue #9): frames start landing in the file
/// again, picking up exactly where the paused recording left off. Errors when
/// nothing is recording, or the recording is not currently paused. A
/// `recording` status is re-emitted on the recording's status channel — there
/// is no distinct "resumed" event.
#[tauri::command]
fn resume_recording(preview: tauri::State<'_, PreviewState>) -> Result<(), String> {
    preview.controller.resume_recording()
}

/// Drives the active source's tape transport — play, pause, stop, fast-forward,
/// rewind (issue #7) — and returns the resulting transport state so the UI can
/// reflect it. Errors when no source is selected, and when the source cannot
/// deliver the command to the deck (issue #32) — a press the tape never sees
/// must fail loudly, not read as "Playing". Works independently of preview:
/// the command acts on the selected source, streaming or not.
#[tauri::command]
fn transport_command(
    command: TransportCommand,
    state: tauri::State<'_, PreviewState>,
) -> Result<TransportState, String> {
    match state.controller.transport(command) {
        None => Err("no DV source selected — scan for sources and select one".into()),
        Some(result) => result.map_err(|error| error.to_string()),
    }
}

/// Reports the active source's current transport state (`None` when no source
/// is selected), so the UI can render the right control states on load.
#[tauri::command]
fn transport_state(state: tauri::State<'_, PreviewState>) -> Option<TransportState> {
    state.controller.transport_state()
}

/// Reports the cassette's recorded date/time (issue #11), read from the most
/// recent preview frame that carried valid REC DATE/REC TIME packs. `None`
/// when no cassette metadata has been seen yet — most tapes carry none, and
/// the UI must render that as an absence, not an error.
#[tauri::command]
fn cassette_metadata(state: tauri::State<'_, PreviewState>) -> Option<RecordedDatetime> {
    state.controller.recorded_datetime()
}

/// Identity of the running application, surfaced to the frontend over IPC.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
}

/// Reports the application's name and version.
pub fn app_info() -> AppInfo {
    AppInfo {
        name: env!("CARGO_PKG_NAME").to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

#[tauri::command]
fn get_app_info() -> AppInfo {
    app_info()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let controller = PreviewController::new(
        Box::new(dv::decoder::FullDvDecoder),
        Box::new(dv::audio::FullDvAudioDecoder),
    );
    // Detect sources once at startup so the UI opens with the catalog's truth;
    // what the catalog contains is the build's concern (mock fixture with
    // `--features mock-source`, nothing until the real adapter lands).
    let mut registry =
        SourceRegistry::new(Box::new(dv::provider::DvSourceProvider), controller.clone());
    registry.scan();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(PreviewState { controller })
        .manage(SourcesState(Mutex::new(registry)))
        .manage(RecordingState {
            factory: Box::new(ProductionSinkFactory),
        })
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            scan_dv_sources,
            select_dv_source,
            start_preview,
            stop_preview,
            start_recording,
            stop_recording,
            recording_state,
            pause_recording,
            resume_recording,
            transport_command,
            transport_state,
            cassette_metadata
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_info_reports_crate_name() {
        assert_eq!(app_info().name, "dvrec");
    }

    #[test]
    fn app_info_reports_a_non_empty_version() {
        assert!(!app_info().version.is_empty());
    }
}
