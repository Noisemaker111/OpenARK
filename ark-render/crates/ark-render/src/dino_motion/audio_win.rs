//! Hybrid Windows audio playback for Dino Books motion:
//! - Procedural stereo magic PCM (`dino_motion::audio`) streamed via a lazy sleeping `waveOut`
//!   worker thread (`0.0% CPU` when nothing is playing, zero Dev Kit `.uasset`s needed).
//! - Real ARK species `USoundCue`s queued cleanly to `UGameplayStatics::PlaySoundAtLocation`
//!   on the game thread.

use crate::ue::{sym, wide};
use core::ffi::c_void;
use dino_motion::audio::SAMPLE_RATE;
use game_toolkit::call::GameFn;
use game_toolkit::ptr::{DefaultUserAddr, GamePtr, Validity};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use windows_sys::Win32::Media::Audio::{
    HWAVEOUT, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEHDR, waveOutClose, waveOutOpen,
    waveOutPrepareHeader, waveOutUnprepareHeader, waveOutWrite,
};

const SYM_PLAY_SOUND_AT_LOC: &str =
    "?PlaySoundAtLocation@UGameplayStatics@@SAXPEAVUObject@@PEAVUSoundBase@@VFVector@@MMMPEAVUSoundAttenuation@@_N@Z";
const SYM_STATIC_FIND_OBJECT: &str =
    "?StaticFindObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W_N@Z";
const SYM_STATIC_LOAD_OBJECT: &str =
    "?StaticLoadObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W2IPEAVUPackageMap@@_N@Z";
const SYM_SOUND_BASE_CLASS: &str = "?StaticClass@USoundBase@@SAPEAVUClass@@XZ";
const ANY_PACKAGE: usize = usize::MAX;

struct AudioQueue {
    clips: VecDeque<Vec<i16>>,
    cues: VecDeque<([f32; 3], String, f32)>,
}

static AUDIO_Q: OnceLock<(Mutex<AudioQueue>, Condvar)> = OnceLock::new();
static WORKER_STARTED: OnceLock<()> = OnceLock::new();

fn queue() -> &'static (Mutex<AudioQueue>, Condvar) {
    AUDIO_Q.get_or_init(|| {
        (Mutex::new(AudioQueue { clips: VecDeque::new(), cues: VecDeque::new() }), Condvar::new())
    })
}

fn ensure_worker() {
    WORKER_STARTED.get_or_init(|| {
        let _ = thread::Builder::new().name("dino-motion-audio".into()).spawn(|| {
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            loop {
                let pcm = {
                    let (lk, cv) = queue();
                    let mut g = match lk.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    while g.clips.is_empty() {
                        g = match cv.wait(g) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                    g.clips.pop_front()
                };
                let Some(mut data) = pcm else { continue };
                if data.is_empty() {
                    continue;
                }
                let dur_ms = (data.len() as u64 / 2 * 1000) / SAMPLE_RATE as u64 + 80;
                unsafe {
                    let mut hwo: HWAVEOUT = core::ptr::null_mut();
                    if waveOutOpen(&mut hwo, u32::MAX, &fmt, 0, 0, 0) != 0 {
                        continue;
                    }
                    let mut hdr = WAVEHDR {
                        lpData: data.as_mut_ptr().cast::<u8>(),
                        dwBufferLength: (data.len() * 2) as u32,
                        dwBytesRecorded: 0,
                        dwUser: 0,
                        dwFlags: 0,
                        dwLoops: 0,
                        lpNext: core::ptr::null_mut(),
                        reserved: 0,
                    };
                    if waveOutPrepareHeader(hwo, &mut hdr, core::mem::size_of::<WAVEHDR>() as u32) == 0 {
                        let _ = waveOutWrite(hwo, &mut hdr, core::mem::size_of::<WAVEHDR>() as u32);
                        thread::sleep(std::time::Duration::from_millis(dur_ms.min(62_000)));
                        let _ = waveOutUnprepareHeader(hwo, &mut hdr, core::mem::size_of::<WAVEHDR>() as u32);
                    }
                    let _ = waveOutClose(hwo);
                }
            }
        });
    });
}

/// Enqueues synthesized stereo `f32` PCM (`-1..1`) onto the lazy sleeping audio worker.
pub fn play_stereo_pcm(stereo: Vec<f32>) {
    if stereo.is_empty() {
        return;
    }
    ensure_worker();
    let i16s: Vec<i16> = stereo.into_iter().map(|s| (s.clamp(-1.0, 1.0) * 32_767.0) as i16).collect();
    let (lk, cv) = queue();
    if let Ok(mut g) = lk.lock() {
        if g.clips.len() >= 4 {
            g.clips.pop_front();
        }
        g.clips.push_back(i16s);
        cv.notify_one();
    }
}

/// Queues a real cooked ARK `USoundCue` to be triggered on the game thread at `pos`.
pub fn queue_world_cue(pos: [f32; 3], cue_path: &str, volume: f32) {
    let (lk, _) = queue();
    if let Ok(mut g) = lk.lock() {
        if g.cues.len() >= 8 {
            g.cues.pop_front();
        }
        g.cues.push_back((pos, cue_path.to_string(), volume.clamp(0.0, 2.0)));
    }
}

/// Clears any pending audio clips/cues when disabled or reset.
pub fn stop_all() {
    if let Some((lk, _)) = AUDIO_Q.get() {
        if let Ok(mut g) = lk.lock() {
            g.clips.clear();
            g.cues.clear();
        }
    }
}

/// Drains queued real ARK species cues on the game thread (no-op when queue is empty).
pub fn flush_world_cues(world_ctx: *mut c_void) {
    if GamePtr::<c_void>::from_ptr(world_ctx).is_none() {
        return;
    }
    let Some((lk, _)) = AUDIO_Q.get() else { return };
    let pending: Vec<_> = match lk.lock() {
        Ok(mut g) => g.cues.drain(..).collect(),
        Err(_) => return,
    };
    if pending.is_empty() {
        return;
    }
    // On Win64 MSVC ABI, 12-byte FVector is passed by pointer (`*const [f32; 3]`), never by value.
    type PlayAtLocFn =
        unsafe extern "system" fn(*mut c_void, *mut c_void, *const [f32; 3], f32, f32, f32, *mut c_void, bool);
    type FindObjFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16, bool) -> *mut c_void;
    type LoadObjFn = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const u16,
        *const u16,
        u32,
        *mut c_void,
        bool,
    ) -> *mut c_void;
    type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;

    let (Some(play_fn), Some(cls_fn)) = (
        sym(SYM_PLAY_SOUND_AT_LOC).and_then(GameFn::<PlayAtLocFn>::from_addr),
        sym(SYM_SOUND_BASE_CLASS).and_then(GameFn::<StaticClassFn>::from_addr),
    ) else {
        return;
    };
    let find_fn = sym(SYM_STATIC_FIND_OBJECT).and_then(GameFn::<FindObjFn>::from_addr);
    let load_fn = sym(SYM_STATIC_LOAD_OBJECT).and_then(GameFn::<LoadObjFn>::from_addr);
    let sound_cls = unsafe { (cls_fn.as_fn())() };
    if !DefaultUserAddr::is_valid(sound_cls as usize) {
        return;
    }
    for (pos, cue_path, vol) in pending {
        let wp = wide(&cue_path);
        let mut cue = find_fn
            .map(|f| unsafe { (f.as_fn())(sound_cls, core::ptr::without_provenance_mut(ANY_PACKAGE), wp.as_ptr(), false) })
            .unwrap_or(core::ptr::null_mut());
        if !DefaultUserAddr::is_valid(cue as usize)
            && let Some(lf) = load_fn
        {
            cue = unsafe { (lf.as_fn())(sound_cls, core::ptr::null_mut(), wp.as_ptr(), core::ptr::null(), 0, core::ptr::null_mut(), true) };
        }
        if DefaultUserAddr::is_valid(cue as usize) {
            unsafe {
                (play_fn.as_fn())(world_ctx, cue, &pos, vol, 1.0, 0.0, core::ptr::null_mut(), false);
            }
        }
    }
}
