//! Capturing sound with WASAPI: one application's audio (and the processes it
//! starts) through process loopback, which needs no driver, or the default
//! microphone. Each source runs on its own thread and fills a queue of
//! 48 kHz, 16-bit, stereo samples.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, eCapture, eConsole,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Threading::{CreateEventW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Interface, PCWSTR, implement};

use crate::encoder::{CHANNELS, FRAME_BYTES, RATE};
use crate::mixer;

/// How much captured sound may wait unread before the oldest is dropped.
const MAX_BACKLOG_FRAMES: usize = RATE as usize;

/// One running capture and what it has heard.
pub struct Source {
    pub queue: Arc<Mutex<VecDeque<i16>>>,
    /// Loudest sample since last read, as f32 bits.
    peak: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Source {
    /// Captures the sound of process `pid` and everything it started.
    pub fn app(pid: u32) -> Result<Source, String> {
        Self::spawn(Target::Process(pid))
    }

    /// Captures the default microphone.
    pub fn microphone() -> Result<Source, String> {
        Self::spawn(Target::Microphone)
    }

    fn spawn(target: Target) -> Result<Source, String> {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let peak = Arc::new(AtomicU32::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let thread = {
            let (queue, peak, stop) = (queue.clone(), peak.clone(), stop.clone());
            std::thread::spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                match open(target) {
                    Ok(stream) => {
                        let _ = ready_tx.send(Ok(()));
                        capture_loop(stream, &queue, &peak, &stop);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })
        };
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(Source { queue, peak, stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                Err("Windows did not answer in time.".to_owned())
            }
        }
    }

    /// The loudest sample since the last call, 0.0 to 1.0.
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::Relaxed))
    }

    /// Whether the capture has ended on its own, for example because the
    /// app closed.
    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy)]
enum Target {
    Process(u32),
    Microphone,
}

struct Stream {
    watch: Option<HANDLE>,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
}

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * FRAME_BYTES as u32,
        nBlockAlign: FRAME_BYTES as u16,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

fn text(e: windows::core::Error) -> String {
    e.message()
}

struct SendClient(IAudioClient);
// The client is created on the activation thread and used on exactly one
// other thread afterwards; COM is initialised multithreaded on both.
unsafe impl Send for SendClient {}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Handler {
    tx: mpsc::Sender<Result<SendClient, String>>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for Handler_Impl {
    fn ActivateCompleted(
        &self,
        operation: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let result = (|| -> Result<SendClient, String> {
            let operation = operation.ok().map_err(text)?;
            let mut hr = windows::core::HRESULT(0);
            let mut unknown = None;
            unsafe { operation.GetActivateResult(&mut hr, &mut unknown).map_err(text)? };
            hr.ok().map_err(text)?;
            let client = unknown.ok_or("No audio client")?.cast::<IAudioClient>().map_err(text)?;
            Ok(SendClient(client))
        })();
        let _ = self.tx.send(result);
        Ok(())
    }
}

fn activate_process_loopback(pid: u32) -> Result<IAudioClient, String> {
    // Kept alive to the end of this function, after the callback ran.
    let mut params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    });
    // The blob only borrows `params`; the variant must never be cleared
    // (that would free memory it does not own), hence ManuallyDrop.
    let mut variant = std::mem::ManuallyDrop::new(PROPVARIANT::default());
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob.cbSize = std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
        inner.Anonymous.blob.pBlobData = &mut *params as *mut AUDIOCLIENT_ACTIVATION_PARAMS as *mut u8;
    }
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Handler { tx }.into();
    let _operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &handler,
        )
        .map_err(text)?
    };
    // The variant points at `params`; keep both alive until the callback ran.
    let Ok(result) = rx.recv_timeout(Duration::from_secs(8)) else {
        // The callback may still run later and read `params` and the handler.
        std::mem::forget(params);
        std::mem::forget(handler);
        return Err("Windows did not answer in time.".to_owned());
    };
    drop(params);
    result.map(|c| c.0)
}

fn open(target: Target) -> Result<Stream, String> {
    unsafe {
        let fmt = format();
        let (client, flags) = match target {
            // Process loopback has no mix format: we name ours and let the
            // engine convert and resample to it.
            Target::Process(pid) => (
                activate_process_loopback(pid)?,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            ),
            Target::Microphone => {
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(text)?;
                let device = enumerator.GetDefaultAudioEndpoint(eCapture, eConsole).map_err(text)?;
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(text)?;
                (
                    client,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                )
            }
        };
        let watch = match target {
            Target::Process(pid) => OpenProcess(PROCESS_SYNCHRONIZE, false, pid).ok(),
            Target::Microphone => None,
        };
        let init = |flags| client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &fmt, None);
        if init(flags).is_err() {
            // Some drivers only take the format with conversion switched on.
            let alt = flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            init(alt).map_err(text)?;
        }
        let event = CreateEventW(None, false, false, PCWSTR::null()).map_err(text)?;
        client.SetEventHandle(event).map_err(text)?;
        let capture: IAudioCaptureClient = client.GetService().map_err(text)?;
        client.Start().map_err(text)?;
        Ok(Stream { watch, client, capture, event })
    }
}

fn capture_loop(stream: Stream, queue: &Mutex<VecDeque<i16>>, peak: &AtomicU32, stop: &AtomicBool) {
    unsafe {
        while !stop.load(Ordering::Relaxed) {
            let waited = WaitForSingleObject(stream.event, 50);
            if waited != WAIT_OBJECT_0 && waited.0 != 0x102 {
                break;
            }
            // The app closed: nothing more will ever arrive.
            if let Some(h) = stream.watch
                && WaitForSingleObject(h, 0) == WAIT_OBJECT_0
            {
                break;
            }
            loop {
                let Ok(frames_in_packet) = stream.capture.GetNextPacketSize() else { return };
                if frames_in_packet == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                if stream.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    return;
                }
                let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    vec![0i16; frames as usize * CHANNELS as usize]
                } else {
                    let bytes = std::slice::from_raw_parts(data, frames as usize * FRAME_BYTES);
                    mixer::samples_from_bytes(bytes)
                };
                let _ = stream.capture.ReleaseBuffer(frames);
                let p = mixer::peak(&samples);
                let old = f32::from_bits(peak.load(Ordering::Relaxed));
                if p > old {
                    peak.store(p.to_bits(), Ordering::Relaxed);
                }
                if let Ok(mut q) = queue.lock() {
                    q.extend(samples);
                    mixer::trim_backlog(&mut q, MAX_BACKLOG_FRAMES);
                }
            }
        }
        let _ = stream.client.Stop();
        let _ = CloseHandle(stream.event);
        if let Some(h) = stream.watch {
            let _ = CloseHandle(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs an audio device and Windows 10 2004 or newer, so it only runs
    /// when asked for: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn process_loopback_opens_and_stays_running() {
        let mut source = Source::app(std::process::id()).expect("process loopback should open");
        std::thread::sleep(Duration::from_millis(600));
        assert!(!source.finished());
        source.stop();
    }
}
