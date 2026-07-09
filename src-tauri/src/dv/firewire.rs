//! Real Firewire (IEEE 1394) DV capture through a native DirectShow graph
//! (ADR-0001), compiled in by `--features firewire-source`. Enumerates the
//! AV/C camcorder that `msdv.sys` exposes, runs a capture graph, and hands
//! raw DV frames to the decode/preview pipeline.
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
    IBaseFilter, ICaptureGraphBuilder2, ICreateDevEnum, IGraphBuilder, IMediaControl,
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

use super::{DvFrame, DvSignal, DvSource, DvSourceInfo, NTSC_FRAME_BYTES, PAL_FRAME_BYTES};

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

            Ok(GraphSource {
                _graph: graph,
                control,
                grabber,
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
}

impl Drop for GraphSource {
    fn drop(&mut self) {
        unsafe {
            let _ = self.control.Stop();
        }
    }
}
