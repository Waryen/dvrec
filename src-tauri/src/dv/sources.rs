//! Source detection & selection (issue #4): a `SourceRegistry` tracks the
//! sources a catalog detects and which one is active, and keeps the preview
//! pipeline pointed at the active source.

use serde::Serialize;

use super::preview::PreviewController;
use super::{DvSourceCatalog, DvSourceInfo};

/// The registry's UI-facing state: what was detected and which source is
/// active. Returned by every scan/select so the UI always renders from the
/// backend's truth.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcesSnapshot {
    pub sources: Vec<DvSourceInfo>,
    pub active_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectSourceError {
    /// The requested id is not among the detected sources (it may have
    /// disappeared since the last scan).
    UnknownSource,
}

impl std::fmt::Display for SelectSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SelectSourceError::UnknownSource => {
                write!(f, "source not detected — rescan and pick a listed source")
            }
        }
    }
}

/// Tracks detected sources and the active selection over a [`DvSourceCatalog`],
/// keeping the preview pipeline pointed at the active source: selecting swaps
/// the source in live, and a rescan that loses the active source falls back to
/// the first remaining one (or stops the preview when none is left).
pub struct SourceRegistry {
    catalog: Box<dyn DvSourceCatalog>,
    preview: PreviewController,
    detected: Vec<DvSourceInfo>,
    active_id: Option<String>,
}

impl SourceRegistry {
    pub fn new(catalog: Box<dyn DvSourceCatalog>, preview: PreviewController) -> Self {
        SourceRegistry {
            catalog,
            preview,
            detected: Vec::new(),
            active_id: None,
        }
    }

    /// Re-enumerates the catalog and reconciles the selection with the result:
    /// a still-present active source is kept, a vanished one is replaced by
    /// the first remaining source, and with nothing detected the preview is
    /// cleared. When nothing was active yet, the first detected source becomes
    /// active (matching the design, where a source is pre-selected).
    pub fn scan(&mut self) -> SourcesSnapshot {
        self.detected = self.catalog.scan();

        let still_present = |id: &String| self.detected.iter().any(|info| &info.id == id);
        if !self.active_id.as_ref().is_some_and(still_present) {
            self.active_id = None;
            match self.detected.first().map(|info| info.id.clone()) {
                Some(first) => {
                    // Ignore an open failure: the source vanished mid-scan and
                    // the next rescan will reconcile again.
                    let _ = self.select(&first);
                }
                None => self.preview.clear_source(),
            }
        }
        self.snapshot()
    }

    /// Makes the source with the given id active and swaps it into the
    /// preview, which switches streams without restarting.
    pub fn select(&mut self, id: &str) -> Result<SourcesSnapshot, SelectSourceError> {
        if !self.detected.iter().any(|info| info.id == id) {
            return Err(SelectSourceError::UnknownSource);
        }
        let source = self
            .catalog
            .open(id)
            .ok_or(SelectSourceError::UnknownSource)?;
        self.preview.set_source(source);
        self.active_id = Some(id.to_string());
        Ok(self.snapshot())
    }

    pub fn snapshot(&self) -> SourcesSnapshot {
        SourcesSnapshot {
            sources: self.detected.clone(),
            active_id: self.active_id.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::audio::MinimalDvAudioDecoder;
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::preview::{PreviewController, PreviewEvent, PreviewTicket};
    use crate::dv::test_support::{assert_close, source_of, top_left_pixel};
    use crate::dv::{DvSource, DvSourceCatalog, DvSourceInfo};
    use std::sync::{Arc, Mutex};

    /// A catalog whose detected sources can be changed between scans, to
    /// simulate devices appearing and disappearing. Each entry opens as a
    /// mock source replaying a solid frame of the entry's color.
    #[derive(Clone)]
    struct StubCatalog {
        entries: Arc<Mutex<Vec<(DvSourceInfo, [u8; 3])>>>,
    }

    impl StubCatalog {
        fn of(entries: &[(&str, [u8; 3])]) -> Self {
            StubCatalog {
                entries: Arc::new(Mutex::new(
                    entries
                        .iter()
                        .map(|(id, color)| (info(id), *color))
                        .collect(),
                )),
            }
        }

        fn set(&self, entries: &[(&str, [u8; 3])]) {
            *self.entries.lock().unwrap() = entries
                .iter()
                .map(|(id, color)| (info(id), *color))
                .collect();
        }
    }

    impl DvSourceCatalog for StubCatalog {
        fn scan(&self) -> Vec<DvSourceInfo> {
            self.entries
                .lock()
                .unwrap()
                .iter()
                .map(|(info, _)| info.clone())
                .collect()
        }

        fn open(&self, id: &str) -> Option<Box<dyn DvSource + Send>> {
            self.entries
                .lock()
                .unwrap()
                .iter()
                .find(|(info, _)| info.id == id)
                .map(|(_, color)| source_of(*color) as _)
        }
    }

    fn info(id: &str) -> DvSourceInfo {
        DvSourceInfo {
            id: id.to_string(),
            name: format!("{id} name"),
            detail: format!("{id} detail"),
        }
    }

    fn registry_over(catalog: &StubCatalog) -> (SourceRegistry, PreviewController) {
        let preview =
            PreviewController::new(Box::new(MinimalDvDecoder), Box::new(MinimalDvAudioDecoder));
        let registry = SourceRegistry::new(Box::new(catalog.clone()), preview.clone());
        (registry, preview)
    }

    fn preview_pixel(preview: &PreviewController, ticket: &PreviewTicket) -> [u8; 3] {
        match preview.next_event(ticket) {
            PreviewEvent::Frame { jpeg, .. } => top_left_pixel(&jpeg),
            other => panic!("expected a preview frame, got {other:?}"),
        }
    }

    #[test]
    fn scan_with_no_sources_reports_an_empty_catalog() {
        let catalog = StubCatalog::of(&[]);
        let (mut registry, preview) = registry_over(&catalog);

        let snapshot = registry.scan();

        assert!(snapshot.sources.is_empty());
        assert_eq!(snapshot.active_id, None);
        assert!(!preview.has_source());
    }

    #[test]
    fn scan_lists_every_detected_source() {
        let catalog = StubCatalog::of(&[("cam-1", [200, 40, 40]), ("cam-2", [40, 200, 40])]);
        let (mut registry, _preview) = registry_over(&catalog);

        let snapshot = registry.scan();

        assert_eq!(
            snapshot.sources,
            vec![info("cam-1"), info("cam-2")],
            "multi-source case: all detected sources are reported",
        );
    }

    #[test]
    fn scan_auto_selects_the_first_source_when_none_is_active() {
        let catalog = StubCatalog::of(&[("cam-1", [200, 40, 40]), ("cam-2", [40, 200, 40])]);
        let (mut registry, preview) = registry_over(&catalog);

        let snapshot = registry.scan();

        assert_eq!(snapshot.active_id.as_deref(), Some("cam-1"));
        let ticket = preview.begin().expect("preview begins");
        assert_close(preview_pixel(&preview, &ticket), [200, 40, 40]);
    }

    #[test]
    fn select_switches_the_active_source_and_the_preview() {
        let catalog = StubCatalog::of(&[("cam-1", [200, 40, 40]), ("cam-2", [40, 200, 40])]);
        let (mut registry, preview) = registry_over(&catalog);
        registry.scan();
        let ticket = preview.begin().expect("preview begins");
        assert_close(preview_pixel(&preview, &ticket), [200, 40, 40]);

        let snapshot = registry.select("cam-2").expect("cam-2 was detected");

        assert_eq!(snapshot.active_id.as_deref(), Some("cam-2"));
        assert_close(
            preview_pixel(&preview, &ticket),
            [40, 200, 40],
            // the running preview switches to the newly selected source
        );
    }

    #[test]
    fn select_rejects_an_unknown_id_and_keeps_the_active_source() {
        let catalog = StubCatalog::of(&[("cam-1", [200, 40, 40])]);
        let (mut registry, _preview) = registry_over(&catalog);
        registry.scan();

        let result = registry.select("ghost");

        assert_eq!(result, Err(SelectSourceError::UnknownSource));
        assert_eq!(registry.snapshot().active_id.as_deref(), Some("cam-1"));
    }

    #[test]
    fn rescan_keeps_a_still_present_active_source() {
        let catalog = StubCatalog::of(&[("cam-1", [200, 40, 40]), ("cam-2", [40, 200, 40])]);
        let (mut registry, _preview) = registry_over(&catalog);
        registry.scan();
        registry.select("cam-2").expect("cam-2 was detected");

        let snapshot = registry.scan();

        assert_eq!(
            snapshot.active_id.as_deref(),
            Some("cam-2"),
            "rescanning must not steal an explicit selection",
        );
    }

    #[test]
    fn rescan_prunes_a_vanished_active_source_and_stops_the_preview() {
        let catalog = StubCatalog::of(&[("cam-1", [200, 40, 40])]);
        let (mut registry, preview) = registry_over(&catalog);
        registry.scan();
        let ticket = preview.begin().expect("preview begins");
        preview_pixel(&preview, &ticket);

        catalog.set(&[]);
        let snapshot = registry.scan();

        assert!(snapshot.sources.is_empty());
        assert_eq!(
            snapshot.active_id, None,
            "a vanished source cannot stay active"
        );
        assert!(!preview.has_source());
        assert!(!preview.is_running(), "preview must stop, not freeze");
    }

    #[test]
    fn rescan_falls_back_to_the_first_remaining_source_when_the_active_one_vanishes() {
        let catalog = StubCatalog::of(&[("cam-1", [200, 40, 40]), ("cam-2", [40, 200, 40])]);
        let (mut registry, preview) = registry_over(&catalog);
        registry.scan();

        catalog.set(&[("cam-2", [40, 200, 40])]);
        let snapshot = registry.scan();

        assert_eq!(snapshot.active_id.as_deref(), Some("cam-2"));
        let ticket = preview.begin().expect("preview begins");
        assert_close(preview_pixel(&preview, &ticket), [40, 200, 40]);
    }

    #[test]
    fn snapshot_serializes_with_camel_case_keys_for_the_ui() {
        let catalog = StubCatalog::of(&[("cam-1", [200, 40, 40])]);
        let (mut registry, _preview) = registry_over(&catalog);
        registry.scan();

        let json = serde_json::to_value(registry.snapshot()).expect("serializable");

        assert_eq!(json["activeId"], "cam-1");
        assert_eq!(json["sources"][0]["id"], "cam-1");
        assert_eq!(json["sources"][0]["name"], "cam-1 name");
        assert_eq!(json["sources"][0]["detail"], "cam-1 detail");
    }
}
