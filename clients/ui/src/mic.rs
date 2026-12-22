//! Push to talk on the desktop UI: a microphone capture stream converted to
//! the brain's 24 kHz mono PCM16 chunks.
//!
//! Windows captures through WASAPI (the same `windows` crate the Windows
//! client uses); Linux reads the default ALSA capture device through
//! libasound loaded at run time (so the build needs no ALSA headers and a
//! machine without sound still builds and runs). Other systems compile a stub
//! that reports no microphone.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

/// A running microphone capture. Dropping it stops the stream.
pub struct Mic {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Mic {
    fn from_thread(stop: Arc<AtomicBool>, thread: JoinHandle<()>) -> Mic {
        Mic {
            stop,
            thread: Some(thread),
        }
    }
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Start capturing from the default microphone. `on_chunk` receives 40 ms
/// PCM16 24 kHz mono chunks (and the tail on stop). The error is a plain
/// sentence for the UI (no microphone, permission refused, device busy).
pub fn start(on_chunk: impl Fn(Vec<u8>) + Send + 'static) -> Result<Mic, String> {
    start_device(String::new(), on_chunk)
}

/// Start capturing from one chosen microphone (`device`: the system default
/// when empty, otherwise a WASAPI device id or friendly name on Windows, or
/// an ALSA PCM name such as `plughw:1,0` on Linux). A device that cannot be
/// opened reports the error; it never silently picks another one.
pub fn start_device(device: String, on_chunk: impl Fn(Vec<u8>) + Send + 'static) -> Result<Mic, String> {
    #[cfg(windows)]
    {
        crate::mic::win::start(Box::new(on_chunk), device)
    }
    #[cfg(target_os = "linux")]
    {
        crate::mic::alsa::start(Box::new(on_chunk), device)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (on_chunk, device);
        Err("no microphone capture on this system".into())
    }
}

/// The capture devices this system offers (a friendly name or id for the
/// Settings picker). Empty when the system cannot list them.
pub fn devices() -> Vec<String> {
    #[cfg(windows)]
    {
        crate::mic::win::devices()
    }
    #[cfg(target_os = "linux")]
    {
        crate::mic::alsa::devices()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Vec::new()
    }
}

// ------------------------------------------------------------------ Windows (WASAPI)

#[cfg(windows)]
mod win {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use freefall_client_core::audio::Capture;
    use windows::Win32::Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient,
        IMMDevice, IMMDeviceCollection, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
        eCapture, eConsole,
    };
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::core::GUID;

    use super::Mic;

    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    pub fn start(on_chunk: Box<dyn Fn(Vec<u8>) + Send>, device: String) -> Result<Mic, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let stop2 = stop.clone();
        let thread: JoinHandle<()> = std::thread::Builder::new()
            .name("freefall-mic".into())
            .spawn(move || run(&stop2, on_chunk, device, ready_tx))
            .map_err(|e| format!("microphone: {e}"))?;
        // Wait until the stream started or failed (the mic opens before the
        // UI shows Listening).
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Mic::from_thread(stop, thread)),
            Ok(Err(e)) => {
                stop.store(true, Ordering::SeqCst);
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                let _ = thread.join();
                Err("microphone: the device did not start".into())
            }
        }
    }

    #[derive(Clone, Copy)]
    enum SampleType {
        F32,
        I16,
        I32,
    }

    fn run(
        stop: &AtomicBool,
        on_chunk: Box<dyn Fn(Vec<u8>) + Send>,
        device: String,
        ready: std::sync::mpsc::Sender<Result<(), String>>,
    ) {
        // SAFETY: this thread owns every COM object it makes and balances
        // CoInitializeEx with CoUninitialize before returning.
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let initialized = hr.is_ok();
            if hr == RPC_E_CHANGED_MODE {
                // Already initialised by the runtime (STA): shared mode audio
                // clients still work on this thread.
            } else if hr.is_err() {
                let _ = ready.send(Err(format!("microphone: COM failed ({hr:?})")));
                return;
            }
            if let Err(e) = run_inner(stop, &on_chunk, &device, &ready) {
                // Ignored when `run_inner` already reported Ok (later failure).
                let _ = ready.send(Err(e));
            }
            if initialized {
                CoUninitialize();
            }
        }
    }

    unsafe fn run_inner(
        stop: &AtomicBool,
        on_chunk: &dyn Fn(Vec<u8>),
        wanted: &str,
        ready: &std::sync::mpsc::Sender<Result<(), String>>,
    ) -> Result<(), String> {
        // SAFETY: all calls follow the WASAPI shared-mode capture sequence;
        // every returned pointer is checked and freed.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("microphone: {e}"))?;
            let device = if wanted.trim().is_empty() {
                enumerator
                    .GetDefaultAudioEndpoint(eCapture, eConsole)
                    .map_err(|_| "No microphone: connect one or check the system sound settings.".to_string())?
            } else {
                find_device(&enumerator, wanted.trim())
                    .ok_or_else(|| format!("No microphone named {wanted:?}: plug it in or pick another in Settings."))?
            };
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("microphone: {e}"))?;
            let mix = client.GetMixFormat().map_err(|e| format!("microphone: {e}"))?;
            let fmt = *mix;
            let channels = fmt.nChannels.max(1) as usize;
            let rate = fmt.nSamplesPerSec.max(1);
            let bits = fmt.wBitsPerSample;
            let (tag, sub_format) = if fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
                // SAFETY: the WAVEFORMATEX came from GetMixFormat; when its
                // tag is extensible the allocation is a WAVEFORMATEXTENSIBLE.
                let ext = (mix as *const WAVEFORMATEXTENSIBLE).read_unaligned();
                (0u16, Some(ext.SubFormat))
            } else {
                (fmt.wFormatTag, None)
            };
            let sample_type = match (tag, bits) {
                (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleType::F32,
                (WAVE_FORMAT_PCM, 16) => SampleType::I16,
                (WAVE_FORMAT_PCM, 32) => SampleType::I32,
                _ => match (
                    sub_format == Some(SUBTYPE_IEEE_FLOAT),
                    sub_format == Some(SUBTYPE_PCM),
                    bits,
                ) {
                    (true, _, 32) => SampleType::F32,
                    (_, true, 16) => SampleType::I16,
                    (_, true, 32) => SampleType::I32,
                    _ => {
                        CoTaskMemFree(Some(mix as *const core::ffi::c_void));
                        return Err(format!("microphone: unsupported sample format ({bits}-bit)"));
                    }
                },
            };
            let init = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                0,
                10_000_000, // 1 s shared-mode buffer (100 ns units)
                0,
                mix as *const WAVEFORMATEX,
                None,
            );
            CoTaskMemFree(Some(mix as *const core::ffi::c_void));
            init.map_err(|e| format!("microphone: cannot open the device ({e})"))?;
            let capture: IAudioCaptureClient = client.GetService().map_err(|e| format!("microphone: {e}"))?;
            client.Start().map_err(|e| format!("microphone: {e}"))?;
            // The stream is open: release `start()` now, not when the capture
            // loop later stops. (Sending after the loop made start() always
            // time out.)
            let _ = ready.send(Ok(()));

            let mut converter = Capture::new(rate, channels);
            let mut failure: Option<String> = None;
            while !stop.load(Ordering::SeqCst) {
                let mut packets = match capture.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(e) => {
                        failure = Some(format!("microphone: {e}"));
                        break;
                    }
                };
                while packets > 0 {
                    let mut data: *mut u8 = std::ptr::null_mut();
                    let mut frames: u32 = 0;
                    let mut flags: u32 = 0;
                    let got = capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None);
                    if let Err(e) = got {
                        failure = Some(format!("microphone: {e}"));
                        break;
                    }
                    let count = frames as usize;
                    let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                    let n = count * channels;
                    let chunks = if silent || data.is_null() || n == 0 {
                        converter.push_f32(&vec![0.0f32; n.max(count * channels)])
                    } else {
                        match sample_type {
                            SampleType::F32 => {
                                let s = std::slice::from_raw_parts(data as *const f32, n);
                                converter.push_f32(s)
                            }
                            SampleType::I16 => {
                                let s = std::slice::from_raw_parts(data as *const i16, n);
                                converter.push_i16(s)
                            }
                            SampleType::I32 => {
                                let s = std::slice::from_raw_parts(data as *const i32, n);
                                let f: Vec<f32> = s.iter().map(|&v| v as f32 / 2_147_483_648.0).collect();
                                converter.push_f32(&f)
                            }
                        }
                    };
                    let _ = capture.ReleaseBuffer(frames);
                    for c in chunks {
                        on_chunk(c);
                    }
                    if failure.is_some() {
                        break;
                    }
                    packets = capture.GetNextPacketSize().unwrap_or_default();
                }
                if failure.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = client.Stop();
            if let Some(tail) = converter.flush() {
                on_chunk(tail);
            }
            match failure {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }
    }

    /// A capture endpoint by exact id or friendly name (both from `devices`).
    unsafe fn find_device(enumerator: &IMMDeviceEnumerator, wanted: &str) -> Option<IMMDevice> {
        // SAFETY: all COM objects are freed here; the returned device is
        // released by the caller.
        unsafe { find(enumerator, wanted) }
    }

    /// The capture devices the system lists: one line per endpoint, its
    /// friendly name when there is one, else its id.
    pub fn devices() -> Vec<String> {
        // SAFETY: COM is initialised for this call and balanced before return.
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let initialized = hr.is_ok();
            let out = match CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) {
                Ok(enumerator) => endpoints(&enumerator).into_iter().map(|(_, name)| name).collect(),
                Err(_) => Vec::new(),
            };
            if initialized {
                CoUninitialize();
            }
            out
        }
    }

    /// PKEY_Device_FriendlyName, the same key the Shell uses for the name the
    /// Sound settings show.
    const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };

    unsafe fn friendly_name(store: &IPropertyStore) -> Option<String> {
        // SAFETY: the property store is the device's own and lives as long as
        // the device guard; the PROPVARIANT is cleared after reading.
        unsafe {
            let mut prop = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
            let name = match PropVariantToStringAlloc(&prop) {
                Ok(pw) => pw.to_string().ok(),
                Err(_) => None,
            };
            let _ = PropVariantClear(&mut prop);
            name.filter(|n| !n.trim().is_empty())
        }
    }

    /// The id of one capture endpoint (stable across renames).
    unsafe fn device_id(device: &IMMDevice) -> Option<String> {
        // SAFETY: GetId returns a string the caller frees with CoTaskMemFree.
        unsafe {
            let pw = device.GetId().ok()?;
            let s = pw.to_string().ok();
            CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
            s.filter(|s| !s.is_empty())
        }
    }

    /// The capture endpoints the system lists, as (id, friendly name), in the
    /// enumerator's order.
    unsafe fn endpoints(enumerator: &IMMDeviceEnumerator) -> Vec<(String, String)> {
        // SAFETY: every interface and returned string is released here.
        unsafe {
            let Ok(collection): Result<IMMDeviceCollection, _> =
                enumerator.EnumAudioEndpoints(windows::Win32::Media::Audio::eCapture, DEVICE_STATE_ACTIVE)
            else {
                return Vec::new();
            };
            let n = collection.GetCount().unwrap_or(0);
            let mut out = Vec::new();
            for i in 0..n {
                let Ok(device) = collection.Item(i) else { continue };
                let Some(id) = device_id(&device) else { continue };
                let name = device
                    .OpenPropertyStore(STGM_READ)
                    .ok()
                    .and_then(|store| friendly_name(&store))
                    .unwrap_or_else(|| id.clone());
                out.push((id, name));
            }
            out
        }
    }

    /// A device by exact id, or by its friendly name (case-insensitive).
    unsafe fn find(enumerator: &IMMDeviceEnumerator, wanted: &str) -> Option<IMMDevice> {
        // SAFETY: all interfaces are freed here; the returned one is released
        // by the caller (it is a COM object owned by this thread).
        unsafe {
            for (id, name) in endpoints(enumerator) {
                if id == wanted || name.eq_ignore_ascii_case(wanted) {
                    if let Ok(device) = enumerator.GetDevice(&windows::core::HSTRING::from(id.as_str())) {
                        return Some(device);
                    }
                }
            }
            None
        }
    }
}

// ------------------------------------------------------------------ Linux (ALSA, loaded at run time)

#[cfg(target_os = "linux")]
mod alsa {
    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use freefall_client_core::audio::Capture;

    use super::Mic;

    type PcmHandle = *mut c_void;
    type OpenFn = unsafe extern "C" fn(*mut PcmHandle, *const c_char, c_int, c_int) -> c_int;
    type SetParamsFn = unsafe extern "C" fn(PcmHandle, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
    type ReadFn = unsafe extern "C" fn(PcmHandle, *mut c_void, c_ulong) -> c_long;
    type RecoverFn = unsafe extern "C" fn(PcmHandle, c_int, c_int) -> c_int;
    type PrepareFn = unsafe extern "C" fn(PcmHandle) -> c_int;
    type CloseFn = unsafe extern "C" fn(PcmHandle) -> c_int;
    type StrErrorFn = unsafe extern "C" fn(c_int) -> *const c_char;
    type NameHintFn = unsafe extern "C" fn(c_int, *const c_char, *mut *mut *mut c_void) -> c_int;
    type NameHintGetFn = unsafe extern "C" fn(*const c_void, *const c_char) -> *mut c_char;
    type NameHintFreeFn = unsafe extern "C" fn(*mut *mut c_void) -> c_int;
    type LibcFreeFn = unsafe extern "C" fn(*mut c_void);

    const STREAM_CAPTURE: c_int = 1;
    const ACCESS_RW_INTERLEAVED: c_int = 3;
    const FORMAT_S16_LE: c_int = 2;

    #[link(name = "dl")]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }
    // dlopen a symbol from the current process (libc and libasound are both
    // loaded); no link-time libc dependency beyond the C runtime already used.
    fn libc_free() -> Option<LibcFreeFn> {
        let name = CString::new("free").unwrap();
        // SAFETY: dlopen(NULL, RTLD_NOW) resolves the symbol in this process.
        unsafe {
            let p = dlsym(std::ptr::null_mut(), name.as_ptr());
            if p.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut c_void, LibcFreeFn>(p))
            }
        }
    }
    const RTLD_NOW: c_int = 2;

    struct Api {
        lib: *mut c_void,
        // (raw pointers: the library stays loaded until this Api drops)
        open: OpenFn,
        set_params: SetParamsFn,
        readi: ReadFn,
        recover: RecoverFn,
        prepare: PrepareFn,
        close: CloseFn,
        strerror: StrErrorFn,
        name_hint: Option<NameHintFn>,
        name_hint_get: Option<NameHintGetFn>,
        name_hint_free: Option<NameHintFreeFn>,
    }

    impl Api {
        fn load() -> Result<Api, String> {
            let names = ["libasound.so.2", "libasound.so"];
            let mut handle = std::ptr::null_mut();
            for n in names {
                let c = CString::new(n).unwrap();
                // SAFETY: dlopen takes a NUL-terminated path and a flag.
                handle = unsafe { dlopen(c.as_ptr(), RTLD_NOW) };
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err("microphone: ALSA is not installed (libasound.so.2)".into());
            }
            // SAFETY: symbols exist in libasound 1.0+.
            unsafe {
                let sym = |name: &str| -> Result<*mut c_void, String> {
                    let c = CString::new(name).unwrap();
                    let p = dlsym(handle, c.as_ptr());
                    if p.is_null() {
                        Err(format!("microphone: ALSA symbol {name} missing"))
                    } else {
                        Ok(p)
                    }
                };
                let api = Api {
                    lib: handle,
                    open: std::mem::transmute::<*mut c_void, OpenFn>(sym("snd_pcm_open")?),
                    set_params: std::mem::transmute::<*mut c_void, SetParamsFn>(sym("snd_pcm_set_params")?),
                    readi: std::mem::transmute::<*mut c_void, ReadFn>(sym("snd_pcm_readi")?),
                    recover: std::mem::transmute::<*mut c_void, RecoverFn>(sym("snd_pcm_recover")?),
                    prepare: std::mem::transmute::<*mut c_void, PrepareFn>(sym("snd_pcm_prepare")?),
                    close: std::mem::transmute::<*mut c_void, CloseFn>(sym("snd_pcm_close")?),
                    strerror: std::mem::transmute::<*mut c_void, StrErrorFn>(sym("snd_strerror")?),
                    name_hint: sym("snd_device_name_hint")
                        .ok()
                        .map(|p| std::mem::transmute::<*mut c_void, NameHintFn>(p)),
                    name_hint_get: sym("snd_device_name_get_hint")
                        .ok()
                        .map(|p| std::mem::transmute::<*mut c_void, NameHintGetFn>(p)),
                    name_hint_free: sym("snd_device_name_free_hint")
                        .ok()
                        .map(|p| std::mem::transmute::<*mut c_void, NameHintFreeFn>(p)),
                };
                Ok(api)
            }
        }
        fn message(&self, code: c_int) -> String {
            // SAFETY: snd_strerror returns a static NUL-terminated string.
            unsafe {
                let p = (self.strerror)(code);
                if p.is_null() {
                    format!("ALSA error {code}")
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            }
        }
    }

    impl Drop for Api {
        fn drop(&mut self) {
            if !self.lib.is_null() {
                // SAFETY: matching dlopen handle.
                unsafe {
                    dlclose(self.lib);
                }
            }
        }
    }
    // SAFETY: the function pointers are plain code addresses in libasound
    // (thread-safe); the handle is only closed when this Api is dropped, on
    // the capture thread that owns it.
    unsafe impl Send for Api {}

    pub fn start(on_chunk: Box<dyn Fn(Vec<u8>) + Send>, device: String) -> Result<Mic, String> {
        let api = Api::load()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let stop2 = stop.clone();
        let thread: JoinHandle<()> = std::thread::Builder::new()
            .name("freefall-mic".into())
            .spawn(move || run(api, &stop2, on_chunk, device, ready_tx))
            .map_err(|e| format!("microphone: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Mic::from_thread(stop, thread)),
            Ok(Err(e)) => {
                stop.store(true, Ordering::SeqCst);
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                let _ = thread.join();
                Err("microphone: the device did not start".into())
            }
        }
    }

    fn run(
        api: Api,
        stop: &AtomicBool,
        on_chunk: Box<dyn Fn(Vec<u8>) + Send>,
        device: String,
        ready: std::sync::mpsc::Sender<Result<(), String>>,
    ) {
        let mut pcm: PcmHandle = std::ptr::null_mut();
        let wanted = device.trim();
        let name = CString::new(if wanted.is_empty() { "default" } else { wanted })
            .unwrap_or_else(|_| CString::new("default").unwrap());
        // SAFETY: ALSA calls on a handle opened here, closed before return.
        let open_res = unsafe { (api.open)(&mut pcm, name.as_ptr(), STREAM_CAPTURE, 0) };
        if open_res < 0 {
            let detail = api.message(open_res);
            let why = if detail.contains("No such file") || detail.contains("cannot find card") {
                "no sound card is available".to_string()
            } else {
                detail
            };
            let _ = ready.send(Err(format!("No microphone: {why}.")));
            return;
        }
        // 24 kHz mono S16_LE; ALSA's plug layer resamples and downmixes when
        // the device runs at another rate (the default device usually goes
        // through PulseAudio/PipeWire's ALSA plugin).
        // SAFETY: valid handle, format/access constants from alsa/pcm.h.
        let params = unsafe { (api.set_params)(pcm, FORMAT_S16_LE, ACCESS_RW_INTERLEAVED, 1, 24_000, 1, 120_000) };
        if params < 0 {
            let msg = api.message(params);
            // SAFETY: closing the handle we opened.
            unsafe {
                (api.close)(pcm);
            }
            let _ = ready.send(Err(format!("microphone: cannot open the device ({msg})")));
            return;
        }
        let _ = ready.send(Ok(()));
        let mut converter = Capture::new(24_000, 1);
        let mut buf = [0i16; 480];
        let mut failure: Option<String> = None;
        // readi blocks for up to a period (10 ms at 480 frames / 48 kHz), so
        // the stop flag is seen promptly even while no audio arrives.
        while !stop.load(Ordering::SeqCst) {
            // SAFETY: buffer holds `buf.len()` frames; readi fills up to that.
            let n = unsafe { (api.readi)(pcm, buf.as_mut_ptr() as *mut c_void, buf.len() as c_ulong) };
            if n < 0 {
                let err = n as c_int;
                // EAGAIN (-11): non-blocking read; retry after a short pause.
                if err == -11 {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                // SAFETY: recover on our handle (EPIPE, suspend, ...).
                let rec = unsafe { (api.recover)(pcm, err, 1) };
                if rec < 0 {
                    failure = Some(format!("microphone: {}", api.message(rec)));
                    break;
                }
                // SAFETY: prepare after recovery.
                unsafe {
                    let _ = (api.prepare)(pcm);
                }
                continue;
            }
            let frames = n as usize;
            if frames == 0 {
                continue;
            }
            for c in converter.push_i16(&buf[..frames]) {
                on_chunk(c);
            }
        }
        if let Some(tail) = converter.flush() {
            on_chunk(tail);
        }
        // SAFETY: closing the handle we opened.
        unsafe {
            (api.close)(pcm);
        }
        if let Some(e) = failure {
            eprintln!("{e}");
        }
    }

    /// The capture PCM names ALSA lists for the `pcm` interface, named
    /// "NAME (description)" when ALSA gives one. Empty when the list call is
    /// missing in this libasound.
    pub fn devices() -> Vec<String> {
        let Ok(api) = Api::load() else {
            return Vec::new();
        };
        let (Some(hint), Some(get), Some(free_hints)) = (api.name_hint, api.name_hint_get, api.name_hint_free) else {
            return Vec::new();
        };
        let Some(free) = libc_free() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let iface = CString::new("pcm").unwrap();
        let mut hints: *mut *mut c_void = std::ptr::null_mut();
        // SAFETY: hint lists are opaque NUL-terminated arrays of opaque
        // pointers, freed with the matching free call.
        unsafe {
            if (hint)(-1, iface.as_ptr(), &mut hints) < 0 || hints.is_null() {
                return out;
            }
            let id_key = CString::new("NAME").unwrap();
            let desc_key = CString::new("DESC").unwrap();
            let mut i = 0isize;
            loop {
                let item = *hints.offset(i);
                if item.is_null() {
                    break;
                }
                i += 1;
                let name = (get)(item, id_key.as_ptr());
                if name.is_null() {
                    continue;
                }
                let n = CStr::from_ptr(name).to_string_lossy().into_owned();
                free(name as *mut c_void);
                // Capture PCMs and the default; skip the many virtual names
                // (null, front:N, ...) that only confuse a picker.
                if n != "default" && !n.starts_with("plughw:") && !n.starts_with("hw:") && !n.starts_with("sysdefault")
                {
                    continue;
                }
                let desc = (get)(item, desc_key.as_ptr());
                let d = if desc.is_null() {
                    String::new()
                } else {
                    let d = CStr::from_ptr(desc).to_string_lossy().into_owned();
                    free(desc as *mut c_void);
                    d
                };
                if d.is_empty() || n == "default" {
                    out.push(n);
                } else {
                    out.push(format!("{n} ({d})"));
                }
            }
            (free_hints)(hints);
        }
        out
    }
}
