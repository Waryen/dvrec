use serde::Serialize;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use tauri::ipc::{Channel, InvokeResponseBody};

pub mod dv;

use dv::preview::PreviewController;
use dv::sources::{SourceRegistry, SourcesSnapshot};

/// Interval between PAL preview frames (~25 fps).
const FRAME_INTERVAL: Duration = Duration::from_millis(40);

/// Holds the preview controller; its source slot is filled by selecting a
/// source through the registry.
struct PreviewState {
    controller: PreviewController,
}

/// Holds the source registry behind the scan/select commands.
struct SourcesState(Mutex<SourceRegistry>);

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

/// Starts preview: streams JPEG frames to the UI over `on_frame` at PAL rate
/// until `stop_preview` (or the channel closes). Frames cross as compact JPEGs,
/// not raw pixels (ADR-0005).
#[tauri::command]
fn start_preview(on_frame: Channel, state: tauri::State<'_, PreviewState>) -> Result<(), String> {
    let controller = state.controller.clone();
    if !controller.has_source() {
        return Err("no DV source selected — scan for sources and select one".into());
    }

    if controller.is_running() {
        return Ok(());
    }
    controller.start();

    thread::spawn(move || {
        while let Some(jpeg) = controller.next_jpeg() {
            if on_frame.send(InvokeResponseBody::Raw(jpeg)).is_err() {
                // The webview went away; stop producing.
                break;
            }
            thread::sleep(FRAME_INTERVAL);
        }
        // Every exit — webview teardown or an exhausted source (e.g. the
        // firewire adapter's no-signal timeout) — must flip the flag, or the
        // preview stays "running" with no producer thread and Start can never
        // respawn it.
        controller.stop();
    });
    Ok(())
}

/// Stops preview; the streaming thread observes the flag and tears down.
#[tauri::command]
fn stop_preview(state: tauri::State<'_, PreviewState>) {
    state.controller.stop();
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
    let controller = PreviewController::new(Box::new(dv::decoder::MinimalDvDecoder));
    // Detect sources once at startup so the UI opens with the catalog's truth;
    // what the catalog contains is the build's concern (mock fixture with
    // `--features mock-source`, nothing until the real adapter lands).
    let mut registry =
        SourceRegistry::new(Box::new(dv::provider::DvSourceProvider), controller.clone());
    registry.scan();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(PreviewState { controller })
        .manage(SourcesState(Mutex::new(registry)))
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            scan_dv_sources,
            select_dv_source,
            start_preview,
            stop_preview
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
