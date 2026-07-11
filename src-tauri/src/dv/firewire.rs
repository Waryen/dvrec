//! Real Firewire (IEEE 1394) DV capture through a native DirectShow graph
//! (ADR-0001), compiled in by `--features firewire-source`. Enumerates the
//! AV/C camcorder that `msdv.sys` exposes, runs a capture graph, hands raw
//! DV frames to the decode/preview pipeline, and drives the deck's tape
//! transport through the capture filter's `IAMExtTransport` (issue #32) —
//! msdv translates each mode change into the matching AV/C VCR command.
//!
//! ## Graph
//!
//! The camcorder appears as a video-input capture filter whose output pin
//! emits interleaved DV25. The grabber demands that raw stream directly —
//! `MEDIATYPE_Interleaved` / `MEDIASUBTYPE_dvsd` — so intelligent connect has
//! nothing to decode and never pulls in the DV Splitter or DV Video Decoder:
//!
//! ```text
//! DV device ─▶ SampleGrabber(dvsd) ─▶ Null Renderer
//! ```
//!
//! Each grabbed sample is one complete raw DV frame (144 000 bytes PAL,
//! 120 000 bytes NTSC), wrapped in a [`DvFrame`] exactly as the `DvSource`
//! port's contract requires (ADR-0002) — decoding is the next stage's job
//! (`DvDecoder` / `DvAudioDecoder`), not this adapter's (ADR-0008 retired an
//! earlier detour where this adapter decoded in-graph and emitted ready
//! pixels instead). The grabber buffers the
//! most recent sample and `next_signal` polls it at the preview's pace,
//! reporting [`DvSignal::NoSignal`] while the graph has no frame to offer
//! (tape-lock delay after start, no tape, dropout) — the preview keeps
//! polling and recovers when frames flow (ADR-0006).
//!
//! ## Threading
//!
//! All COM work lives on one dedicated worker thread that joins the
//! multithreaded apartment once and owns every DirectShow object for the app's
//! lifetime; the public API talks to it over channels. Nothing here may
//! initialize COM on the caller's thread: the first scan runs on the *main*
//! thread before the window exists, and tao's window creation panics with
//! `RPC_E_CHANGED_MODE` if the main thread was already pulled into the MTA
//! (this crashed the app on launch). The channel round-trip also keeps
//! interface pointers on their home thread, so `FirewireDvSource` is an
//! ordinary `Send` handle with no `unsafe impl`.

// The hand-declared SampleGrabber vtable mirrors qedit.h's PascalCase names.
#![allow(non_snake_case)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::thread;

use windows::core::{
    interface, IUnknown, IUnknown_Vtbl, Interface, BSTR, GUID, HRESULT, PCWSTR, VARIANT,
};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Media::DirectShow::{
    IAMExtTransport, IBaseFilter, ICaptureGraphBuilder2, ICreateDevEnum, IGraphBuilder,
    IMediaControl,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_CaptureGraphBuilder2, CLSID_FilterGraph, CLSID_SystemDeviceEnum,
    CLSID_VideoInputDeviceCategory, MEDIATYPE_Interleaved, AM_MEDIA_TYPE,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IEnumMoniker, IMoniker, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};

use super::{
    DvFrame, DvSignal, DvSource, DvSourceInfo, TransportCommand, TransportError, TransportState,
    NTSC_FRAME_BYTES, PAL_FRAME_BYTES,
};

// The SampleGrabber / Null Renderer pair lives in qedit.dll, which the
// Windows SDK metadata (and therefore windows-rs) does not describe, so their
// CLSIDs are declared by hand. Every other CLSID/GUID comes from
// `Win32::Media::MediaFoundation` (imported above) — do not re-type GUIDs
// that the crate already exports.
const CLSID_SAMPLE_GRABBER: GUID = GUID::from_u128(0xc1f400a0_3f08_11d3_9f0b_006008039e37);
const CLSID_NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);

/// DirectShow's DV subtype — `MAKEFOURCC('d','v','s','d')` — is what a real
/// camcorder's capture filter actually connects as. windows-rs 0.58's
/// `MediaFoundation` module exports two neighbors that are *not* this and
/// must not be substituted: `MEDIASUBTYPE_DVSD` (uppercase FourCC, a
/// different GUID: `0x44535644...`) and `MFVideoFormat_DVSD` (Media
/// Foundation's own tag, not a DirectShow `AM_MEDIA_TYPE` subtype, even
/// though it happens to carry this same numeric value) — so this one is
/// declared by hand rather than reusing either.
#[allow(non_upper_case_globals)]
const MEDIASUBTYPE_dvsd: GUID = GUID::from_u128(0x64737664_0000_0010_8000_00aa00389b71);

/// `msdv.sys` publishes the camcorder under the AV/C bus enumerator, so its
/// device path starts with this prefix — the discriminator that separates DV
/// decks from webcams inside the same "video input" category.
const AVC_DEVICE_PATH_PREFIX: &str = r"\\?\avc#";

// edevdefs.h's external-device transport modes are also absent from the
// Windows SDK metadata, so the modes the UI drives are declared by hand
// (issue #32). Values are `ED_BASE (0x1000) + 200…205`, unchanged since
// DirectX Media 6; `msdv.sys` translates each into the matching AV/C VCR
// transport command on the wire (ADR-0001).
const ED_MODE_PLAY: i32 = 0x1000 + 200;
const ED_MODE_STOP: i32 = 0x1000 + 201;
/// "Freeze" is edevdefs.h's name for pause.
const ED_MODE_FREEZE: i32 = 0x1000 + 202;
const ED_MODE_FF: i32 = 0x1000 + 204;
const ED_MODE_REW: i32 = 0x1000 + 205;

/// The external-device transport mode each UI command drives the deck into.
fn mode_of(command: TransportCommand) -> i32 {
    match command {
        TransportCommand::Play => ED_MODE_PLAY,
        TransportCommand::Pause => ED_MODE_FREEZE,
        TransportCommand::Stop => ED_MODE_STOP,
        TransportCommand::FastForward => ED_MODE_FF,
        TransportCommand::Rewind => ED_MODE_REW,
    }
}

/// The transport state a deck-reported mode reads back as. Modes the UI does
/// not model (record, step, shuttle, …) read as `Stopped` — the readout shows
/// only states its buttons can produce, and never invents motion.
fn state_of_mode(mode: i32) -> TransportState {
    match mode {
        ED_MODE_PLAY => TransportState::Playing,
        ED_MODE_FREEZE => TransportState::Paused,
        ED_MODE_FF => TransportState::FastForwarding,
        ED_MODE_REW => TransportState::Rewinding,
        _ => TransportState::Stopped,
    }
}

/// The classic qedit.dll SampleGrabber interface, declared by hand for the
/// same metadata reason as its CLSID above. Vtable order follows qedit.h
/// (hence the module-level lint allowance for its PascalCase names); only the
/// buffered-sample subset is exercised.
#[interface("6B652FFF-11FE-4FCE-92AD-0266B5D7C78F")]
unsafe trait ISampleGrabber: IUnknown {
    unsafe fn SetOneShot(&self, one_shot: BOOL) -> HRESULT;
    unsafe fn SetMediaType(&self, media_type: *const AM_MEDIA_TYPE) -> HRESULT;
    unsafe fn GetConnectedMediaType(&self, media_type: *mut AM_MEDIA_TYPE) -> HRESULT;
    unsafe fn SetBufferSamples(&self, buffer_them: BOOL) -> HRESULT;
    unsafe fn GetCurrentBuffer(&self, buffer_size: *mut i32, buffer: *mut c_void) -> HRESULT;
    unsafe fn GetCurrentSample(&self, sample: *mut *mut c_void) -> HRESULT;
    unsafe fn SetCallback(&self, callback: *mut c_void, which_method: i32) -> HRESULT;
}

/// Work the public API posts to the COM worker thread. Every variant carries
/// the sender for its reply (fire-and-forget for `Close`).
enum Request {
    Scan(mpsc::Sender<Vec<DvSourceInfo>>),
    Open(String, mpsc::Sender<Option<u64>>),
    NextSignal(u64, mpsc::Sender<DvSignal>),
    Transport(u64, TransportCommand, mpsc::Sender<Result<(), TransportError>>),
    TransportState(u64, mpsc::Sender<TransportState>),
    Close(u64),
}

/// Hands out the channel to the lazily-spawned COM worker thread.
fn worker() -> &'static mpsc::Sender<Request> {
    static WORKER: OnceLock<mpsc::Sender<Request>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("dv-firewire-com".into())
            .spawn(move || serve(receiver))
            .expect("the firewire COM worker thread must spawn");
        sender
    })
}

/// Posts one request and waits for its reply; `None` when the worker is gone
/// (it never exits on its own — this is belt-and-braces, not a code path).
fn round_trip<T>(build: impl FnOnce(mpsc::Sender<T>) -> Request) -> Option<T> {
    let (reply, response) = mpsc::channel();
    worker().send(build(reply)).ok()?;
    response.recv().ok()
}

/// The worker thread: joins the MTA once, then owns every DirectShow object —
/// open graphs live in `graphs`, keyed by the handle their `FirewireDvSource`
/// carries.
fn serve(receiver: mpsc::Receiver<Request>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut graphs: HashMap<u64, GraphSource> = HashMap::new();
    let mut next_handle: u64 = 0;
    while let Ok(request) = receiver.recv() {
        match request {
            Request::Scan(reply) => {
                let _ = reply.send(scan_devices());
            }
            Request::Open(id, reply) => {
                let handle = match GraphSource::build(&id) {
                    Ok(graph) => {
                        next_handle += 1;
                        graphs.insert(next_handle, graph);
                        Some(next_handle)
                    }
                    Err(error) => {
                        eprintln!("firewire: opening {id} failed: {error}");
                        None
                    }
                };
                let _ = reply.send(handle);
            }
            Request::NextSignal(handle, reply) => {
                // A closed (or never-opened) handle has no signal to offer.
                let signal = graphs
                    .get_mut(&handle)
                    .map_or(DvSignal::NoSignal, GraphSource::next_signal);
                let _ = reply.send(signal);
            }
            Request::Transport(handle, command, reply) => {
                // A closed (or never-opened) handle has no deck to drive —
                // that is a rejection, never silent acceptance (issue #32).
                let result = graphs.get_mut(&handle).map_or(
                    Err(TransportError::Rejected("the source is closed".into())),
                    |graph| graph.transport(command),
                );
                let _ = reply.send(result);
            }
            Request::TransportState(handle, reply) => {
                let state = graphs
                    .get(&handle)
                    .map_or(TransportState::Stopped, GraphSource::transport_state);
                let _ = reply.send(state);
            }
            Request::Close(handle) => {
                graphs.remove(&handle);
            }
        }
    }
}

/// Enumerates connected DV devices: video-input devices living on the AV/C
/// bus. The device path doubles as the source id, so `open` can re-find the
/// exact device.
pub fn enumerate() -> Vec<DvSourceInfo> {
    round_trip(Request::Scan).unwrap_or_default()
}

/// A handle to a running DirectShow capture graph living on the COM worker
/// thread; frames are fetched over the channel. Dropping the handle tears the
/// graph down.
pub struct FirewireDvSource {
    handle: u64,
}

impl FirewireDvSource {
    /// Opens the device with the given id (its device path) and starts the
    /// capture graph. `None` (with the cause on stderr — spike-grade
    /// diagnostics) when the device is gone or the graph won't build, which
    /// the registry surfaces as "source not detected".
    pub fn open(id: &str) -> Option<FirewireDvSource> {
        let id = id.to_string();
        round_trip(|reply| Request::Open(id, reply))
            .flatten()
            .map(|handle| FirewireDvSource { handle })
    }
}

impl DvSource for FirewireDvSource {
    /// Fetches the graph's latest raw DV frame, or reports signal loss while
    /// the graph has none to offer (tape-lock delay after start, no tape,
    /// dropout). The preview polls at frame cadence and recovers as soon as
    /// frames flow again — no blocking wait here, so stop/select stay
    /// responsive.
    fn next_signal(&mut self) -> DvSignal {
        round_trip(|reply| Request::NextSignal(self.handle, reply)).unwrap_or(DvSignal::NoSignal)
    }

    /// Drives the deck's tape transport over the graph's `IAMExtTransport`
    /// (issue #32); the command crosses to the COM worker that owns the
    /// interface. A failure — device without a controllable transport, driver
    /// refusal, vanished worker — is reported, never swallowed: pretending a
    /// command succeeded is exactly the bug this closes.
    fn transport(&mut self, command: TransportCommand) -> Result<(), TransportError> {
        round_trip(|reply| Request::Transport(self.handle, command, reply)).unwrap_or_else(|| {
            Err(TransportError::Rejected(
                "the capture worker is unavailable".into(),
            ))
        })
    }

    /// The transport mode the deck itself reports over `IAMExtTransport`,
    /// translated to the UI's vocabulary — the readout reflects the deck, not
    /// the last button pressed. `Stopped` when the deck cannot report.
    fn transport_state(&self) -> TransportState {
        round_trip(|reply| Request::TransportState(self.handle, reply))
            .unwrap_or(TransportState::Stopped)
    }
}

impl Drop for FirewireDvSource {
    fn drop(&mut self) {
        let _ = worker().send(Request::Close(self.handle));
    }
}

// Everything below runs exclusively on the COM worker thread.

/// Reads a named BSTR property (e.g. `FriendlyName`, `DevicePath`) from a
/// device moniker's property bag.
fn read_bag_string(bag: &IPropertyBag, property: &str) -> Option<String> {
    let name: Vec<u16> = property.encode_utf16().chain(std::iter::once(0)).collect();
    let mut value = VARIANT::default();
    unsafe {
        bag.Read(PCWSTR(name.as_ptr()), &mut value, None).ok()?;
    }
    BSTR::try_from(&value).ok().map(|text| text.to_string())
}

/// Yields every moniker in the system's video-input device category (which is
/// where `msdv.sys` registers DV camcorders), with its property bag.
fn video_input_monikers() -> Vec<(IMoniker, IPropertyBag)> {
    let mut found = Vec::new();
    unsafe {
        let dev_enum: ICreateDevEnum =
            match CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER) {
                Ok(instance) => instance,
                Err(error) => {
                    eprintln!("firewire: device enumerator unavailable: {error}");
                    return found;
                }
            };
        let mut enumerator: Option<IEnumMoniker> = None;
        // S_FALSE (empty category) leaves the enumerator as None.
        if dev_enum
            .CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut enumerator, 0)
            .is_err()
        {
            return found;
        }
        let Some(enumerator) = enumerator else {
            return found;
        };
        loop {
            let mut monikers = [None];
            if enumerator.Next(&mut monikers, None) != windows::Win32::Foundation::S_OK {
                break;
            }
            let Some(moniker) = monikers[0].take() else {
                break;
            };
            if let Ok(bag) = moniker.BindToStorage::<_, _, IPropertyBag>(None, None) {
                found.push((moniker, bag));
            }
        }
    }
    found
}

/// Worker-side scan: AV/C devices in the video-input category.
fn scan_devices() -> Vec<DvSourceInfo> {
    video_input_monikers()
        .into_iter()
        .filter_map(|(_, bag)| {
            let path = read_bag_string(&bag, "DevicePath")?;
            if !path
                .to_ascii_lowercase()
                .starts_with(AVC_DEVICE_PATH_PREFIX)
            {
                return None;
            }
            Some(DvSourceInfo {
                name: read_bag_string(&bag, "FriendlyName")
                    .unwrap_or_else(|| "DV device".to_string()),
                detail: "Firewire (AV/C) DV device".to_string(),
                id: path,
            })
        })
        .collect()
}

/// A running DirectShow capture graph over one DV device. Holding the COM
/// pointers keeps the graph alive; drop stops it. Lives on the worker thread
/// only.
struct GraphSource {
    // Kept for graph lifetime even though only `control` and `grabber` are
    // called after construction.
    _graph: IGraphBuilder,
    control: IMediaControl,
    grabber: ISampleGrabber,
    /// The device filter's external-transport interface — msdv's bridge to
    /// the camcorder's AV/C VCR subunit (ADR-0001, issue #32). `None` when
    /// the device does not expose one (then every transport command is
    /// rejected as unsupported rather than silently dropped).
    transport: Option<IAMExtTransport>,
}

impl GraphSource {
    fn build(id: &str) -> windows::core::Result<GraphSource> {
        unsafe {
            let device = Self::bind_device(id)?;

            let graph: IGraphBuilder =
                CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER)?;
            let builder: ICaptureGraphBuilder2 =
                CoCreateInstance(&CLSID_CaptureGraphBuilder2, None, CLSCTX_INPROC_SERVER)?;
            builder.SetFiltergraph(&graph)?;

            graph.AddFilter(&device, windows::core::w!("DV device"))?;

            let grabber_filter: IBaseFilter =
                CoCreateInstance(&CLSID_SAMPLE_GRABBER, None, CLSCTX_INPROC_SERVER)?;
            graph.AddFilter(&grabber_filter, windows::core::w!("Sample grabber"))?;
            let grabber: ISampleGrabber = grabber_filter.cast()?;

            // Demanding the raw interleaved DV subtype here is what keeps
            // intelligent connect from pulling the DV Splitter and DV Video
            // Decoder into the graph: with nothing downstream that needs
            // decoded video, SampleGrabber connects straight to the device's
            // raw output pin instead.
            let mut wanted = AM_MEDIA_TYPE::default();
            wanted.majortype = MEDIATYPE_Interleaved;
            wanted.subtype = MEDIASUBTYPE_dvsd;
            grabber.SetMediaType(&wanted).ok()?;
            grabber.SetOneShot(BOOL(0)).ok()?;
            grabber.SetBufferSamples(BOOL(1)).ok()?;

            let null_renderer: IBaseFilter =
                CoCreateInstance(&CLSID_NULL_RENDERER, None, CLSCTX_INPROC_SERVER)?;
            graph.AddFilter(&null_renderer, windows::core::w!("Null renderer"))?;

            builder.RenderStream(
                None,
                &MEDIATYPE_Interleaved,
                &device,
                &grabber_filter,
                &null_renderer,
            )?;

            let control: IMediaControl = graph.cast()?;
            control.Run()?;

            // The transport interface lives on the device filter itself, not
            // the graph. Its absence is not an open error — the device still
            // streams — it just means transport commands will be rejected.
            let transport: Option<IAMExtTransport> = device.cast().ok();

            Ok(GraphSource {
                _graph: graph,
                control,
                grabber,
                transport,
            })
        }
    }

    /// Re-finds the enumerated device by its device path and binds its
    /// DirectShow capture filter.
    unsafe fn bind_device(id: &str) -> windows::core::Result<IBaseFilter> {
        for (moniker, bag) in video_input_monikers() {
            if read_bag_string(&bag, "DevicePath").as_deref() != Some(id) {
                continue;
            }
            return moniker.BindToObject::<_, _, IBaseFilter>(None, None);
        }
        Err(windows::core::Error::new(
            windows::Win32::Foundation::E_FAIL,
            "DV device no longer enumerable",
        ))
    }

    /// Fetches the grabber's latest raw DV frame, or reports signal loss when
    /// it has none to offer. `GetCurrentBuffer` fails with VFW_E_WRONG_STATE
    /// until the first sample lands (msdv takes a moment to lock onto the
    /// tape after the graph starts) — that stretch, and any transient
    /// probe/fill hiccup, is a `NoSignal` tick the caller polls through at
    /// frame cadence, not the end of the stream. A complete raw DV frame is
    /// exactly `PAL_FRAME_BYTES` or `NTSC_FRAME_BYTES`; any other size
    /// (partial buffer, unexpected format) is `NoSignal` too — there is no
    /// partial-frame case worth assembling here.
    fn next_signal(&mut self) -> DvSignal {
        let mut size: i32 = 0;
        let probed = unsafe {
            self.grabber
                .GetCurrentBuffer(&mut size, std::ptr::null_mut())
        };
        let frame_len = size as usize;
        let is_frame =
            probed.is_ok() && (frame_len == PAL_FRAME_BYTES || frame_len == NTSC_FRAME_BYTES);
        if !is_frame {
            return DvSignal::NoSignal;
        }
        let mut dv = vec![0u8; frame_len];
        let filled = unsafe {
            self.grabber
                .GetCurrentBuffer(&mut size, dv.as_mut_ptr() as *mut c_void)
        };
        if filled.is_ok() {
            DvSignal::Frame(DvFrame::new(dv))
        } else {
            DvSignal::NoSignal
        }
    }

    /// Sends one transport command to the deck as an external-device mode
    /// change (issue #32), or reports why it could not: the device exposes no
    /// transport interface, or the driver refused the mode. Success means
    /// msdv accepted the mode and issues the AV/C command — the mechanism may
    /// still take a moment to physically respond, which the state readout
    /// (`transport_state`, polled by the UI) tracks from the deck's own
    /// reports.
    fn transport(&mut self, command: TransportCommand) -> Result<(), TransportError> {
        let Some(transport) = &self.transport else {
            return Err(TransportError::Unsupported);
        };
        unsafe { transport.SetMode(mode_of(command)) }
            .map_err(|error| TransportError::Rejected(error.to_string()))
    }

    /// The transport mode the deck currently reports, in the UI's vocabulary.
    /// A device without the interface, or a driver that cannot report a mode
    /// right now, reads as `Stopped` — the least-claiming state.
    fn transport_state(&self) -> TransportState {
        self.transport
            .as_ref()
            .and_then(|transport| unsafe { transport.Mode() }.ok())
            .map_or(TransportState::Stopped, state_of_mode)
    }
}

impl Drop for GraphSource {
    fn drop(&mut self) {
        unsafe {
            let _ = self.control.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_each_command_to_its_external_device_mode() {
        assert_eq!(mode_of(TransportCommand::Play), ED_MODE_PLAY);
        assert_eq!(
            mode_of(TransportCommand::Pause),
            ED_MODE_FREEZE,
            "edevdefs calls pause \"freeze\"",
        );
        assert_eq!(mode_of(TransportCommand::Stop), ED_MODE_STOP);
        assert_eq!(mode_of(TransportCommand::FastForward), ED_MODE_FF);
        assert_eq!(mode_of(TransportCommand::Rewind), ED_MODE_REW);
    }

    #[test]
    fn every_command_round_trips_through_the_deck_reported_mode() {
        // put_Mode then get_Mode must land the readout on the state the
        // button meant — the mapping pair may not disagree with itself.
        let cases = [
            (TransportCommand::Play, TransportState::Playing),
            (TransportCommand::Pause, TransportState::Paused),
            (TransportCommand::Stop, TransportState::Stopped),
            (TransportCommand::FastForward, TransportState::FastForwarding),
            (TransportCommand::Rewind, TransportState::Rewinding),
        ];
        for (command, state) in cases {
            assert_eq!(state_of_mode(mode_of(command)), state);
        }
    }

    #[test]
    fn an_unmodeled_mode_reads_as_stopped() {
        const ED_MODE_RECORD: i32 = 0x1000 + 206;
        assert_eq!(state_of_mode(ED_MODE_RECORD), TransportState::Stopped);
        assert_eq!(state_of_mode(0), TransportState::Stopped);
    }
}
