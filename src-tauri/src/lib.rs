use serde::Serialize;
use std::thread;
use std::time::Duration;
use tauri::ipc::{Channel, InvokeResponseBody};

pub mod dv;

use dv::preview::PreviewController;

/// Interval between PAL preview frames (~25 fps).
const FRAME_INTERVAL: Duration = Duration::from_millis(40);

/// Holds the preview controller, if a DV source is available in this build.
struct PreviewState {
    controller: Option<PreviewController>,
}

/// Starts preview: streams JPEG frames to the UI over `on_frame` at PAL rate
/// until `stop_preview` (or the channel closes). Frames cross as compact JPEGs,
/// not raw pixels (ADR-0005).
#[tauri::command]
fn start_preview(
    on_frame: Channel,
    state: tauri::State<'_, PreviewState>,
) -> Result<(), String> {
    let controller = state
        .controller
        .clone()
        .ok_or("no DV source in this build (rebuild with --features mock-source)")?;

    if controller.is_running() {
        return Ok(());
    }
    controller.start();

    thread::spawn(move || {
        while let Some(jpeg) = controller.next_jpeg() {
            if on_frame.send(InvokeResponseBody::Raw(jpeg)).is_err() {
                // The webview went away; stop producing.
                controller.stop();
                break;
            }
            thread::sleep(FRAME_INTERVAL);
        }
    });
    Ok(())
}

/// Stops preview; the streaming thread observes the flag and tears down.
#[tauri::command]
fn stop_preview(state: tauri::State<'_, PreviewState>) {
    if let Some(controller) = &state.controller {
        controller.stop();
    }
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
    // A DV source (and thus preview) is only available in a mock-source build
    // until the real Firewire adapter lands (#2 remainder).
    #[cfg(feature = "mock-source")]
    let controller = {
        use dv::{provider::DvSourceProvider, DvSourceCatalog};
        let controller = PreviewController::new(Box::new(dv::decoder::MinimalDvDecoder));
        let source = DvSourceProvider
            .open(&DvSourceProvider.scan()[0].id)
            .expect("the mock build always bundles one source");
        controller.set_source(source);
        Some(controller)
    };
    #[cfg(not(feature = "mock-source"))]
    let controller: Option<PreviewController> = None;

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(PreviewState { controller })
        .invoke_handler(tauri::generate_handler![
            get_app_info,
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
