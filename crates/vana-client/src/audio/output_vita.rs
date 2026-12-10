//! The PS Vita's output (SceAudio) feeding the mixer: one main port at 48 kHz stereo, written from a thread of its
//! own on cores 1-2 at a higher priority than the loaders, so a model decode can't starve the sound.

use super::mixer::Mixer;
use anyhow::{Result, bail};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The port's rate (the main port takes 48 kHz only) and its block: 512 frames, ~10.7 ms.
const RATE: u32 = 48000;
const BLOCK: usize = 512;
/// SCE_AUDIO_OUT_PORT_TYPE_MAIN, SCE_AUDIO_OUT_MODE_STEREO, the volume flags for both channels, 0 dB.
const PORT_MAIN: i32 = 0;
const STEREO: i32 = 1;
const BOTH: i32 = 3;
const VOLUME_0DB: i32 = 32768;
/// The audio thread's priority: above the default user priority (160; lower is higher), below the system's.
const PRIORITY: i32 = 96;

unsafe extern "C" {
    fn sceAudioOutOpenPort(kind: i32, len: i32, freq: i32, mode: i32) -> i32;
    fn sceAudioOutReleasePort(port: i32) -> i32;
    fn sceAudioOutOutput(port: i32, buf: *const i16) -> i32;
    fn sceAudioOutSetVolume(port: i32, flag: i32, vol: *const i32) -> i32;
    fn sceKernelChangeThreadPriority(thid: i32, priority: i32) -> i32;
    fn sceKernelGetThreadCurrentPriority() -> i32;
}

pub struct Output {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub host: String,
    pub rate: u32,
}

impl Drop for Output {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Waits out the block being played (~11 ms): Vita3K crashed when the app exited under a running port.
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What an output stream plays: interleaved stereo f32 frames, filled whole.
pub trait Render: Send + 'static {
    fn render(&mut self, out: &mut [f32]);
}

impl Render for Mixer {
    fn render(&mut self, out: &mut [f32]) {
        Mixer::render(self, out);
    }
}

/// Opens the main port; `device` is ignored (the Vita has one output). `make` builds the renderer.
pub fn open<R: Render>(_device: Option<&str>, make: impl FnOnce(u32) -> R) -> Result<Output> {
    let port = unsafe { sceAudioOutOpenPort(PORT_MAIN, BLOCK as i32, RATE as i32, STEREO) };
    if port < 0 {
        bail!("sceAudioOutOpenPort: {port:#x}");
    }
    let vol = [VOLUME_0DB; 2];
    unsafe { sceAudioOutSetVolume(port, BOTH, vol.as_ptr()) };
    let mut mixer = make(RATE);
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let thread = std::thread::Builder::new().name("audio-out".into()).stack_size(256 << 10).spawn(move || {
        crate::vita::sys::pin("audio-out", 0b110);
        let before = unsafe { sceKernelGetThreadCurrentPriority() };
        let r = unsafe { sceKernelChangeThreadPriority(0, PRIORITY) };
        log::info!("thread audio-out: priority {before} -> {} (result {r:#x})", unsafe {
            sceKernelGetThreadCurrentPriority()
        });
        let mut buf = vec![0.0f32; BLOCK * 2];
        // Two blocks in turn: the port reads one while the next is mixed.
        let mut pcm = [vec![0i16; BLOCK * 2], vec![0i16; BLOCK * 2]];
        let mut k = 0;
        // The mix's own time (decoding included), logged every 10 s: its share of a core.
        let (mut mixing, mut worst, mut since) = (0.0f32, 0.0f32, std::time::Instant::now());
        // Pops: blocks handed over late (more than 1.5 blocks since the last went out: the port may have run dry)
        // and samples the mix pushed past full scale (clamped).
        let (mut late, mut clipped, mut last_out) = (0u32, 0u32, None::<std::time::Instant>);
        let block_secs = BLOCK as f32 / RATE as f32;
        while !s.load(Ordering::Relaxed) {
            let t = std::time::Instant::now();
            mixer.render(&mut buf);
            let took = t.elapsed().as_secs_f32();
            (mixing, worst) = (mixing + took, worst.max(took));
            if since.elapsed().as_secs_f32() >= 10.0 {
                let secs = since.elapsed().as_secs_f32();
                log::info!(
                    "audio: mixing {:.1}% of a core (worst block {:.2} ms of {:.1}); {late} blocks late, {clipped} samples clipped",
                    mixing / secs * 100.0,
                    worst * 1000.0,
                    block_secs * 1000.0
                );
                (mixing, worst, since, late, clipped) = (0.0, 0.0, std::time::Instant::now(), 0, 0);
            }
            for (o, x) in pcm[k].iter_mut().zip(&buf) {
                clipped += (x.abs() > 1.0) as u32;
                *o = (x.clamp(-1.0, 1.0) * 32767.0) as i16;
            }
            if last_out.is_some_and(|t: std::time::Instant| t.elapsed().as_secs_f32() > block_secs * 1.5) {
                late += 1;
            }
            // Blocks until the port takes the block: this paces the thread.
            let r = unsafe { sceAudioOutOutput(port, pcm[k].as_ptr()) };
            last_out = Some(std::time::Instant::now());
            if r < 0 {
                log::warn!("sceAudioOutOutput: {r:#x}; audio stopped");
                break;
            }
            k ^= 1;
        }
        unsafe {
            sceAudioOutOutput(port, std::ptr::null());
            sceAudioOutReleasePort(port);
        }
    })?;
    Ok(Output { stop, thread: Some(thread), host: "SceAudio".into(), rate: RATE })
}
