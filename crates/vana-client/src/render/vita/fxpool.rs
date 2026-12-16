//! Two worker threads, pinned to cores 1 and 2, that help the main thread (core 0) with a job: the effects'
//! per-element update (EffectsGl::update) splits across up to three cores within the frame. The workers stay alive
//! between frames: spawning a thread took ~2-4 ms on the console (sub-area timing, "thread spawned"). A job is a
//! closure every thread calls; it takes its share of the work itself (an atomic counter over chunks).
//!
//! The caller never waits for a worker that has not started: build 146 waited for both workers to report back and
//! froze on the console a few frames after zone-in (run 093: the main thread stopped, network and audio ran on; the
//! emulator never showed it). Now a worker joins a job only while it is open, the caller does whatever is left, then
//! closes the job and waits only for workers inside it (each a chunk at most from done). A worker that never wakes
//! costs its help, not the frame.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

unsafe extern "C" {
    fn sceKernelChangeThreadPriority(thid: i32, priority: i32) -> i32;
}

/// The workers' priority: above the loaders' default 160 (lower is higher: a model decode on the same core must not
/// hold the frame up), below the audio thread's 96.
const PRIORITY: i32 = 140;

/// The job: a closure on the caller's stack, its lifetime erased (the caller waits for every worker inside it).
#[derive(Clone, Copy)]
struct Job(*const (dyn Fn(usize) + Sync));
unsafe impl Send for Job {}

struct State {
    /// Bumped for each job; a worker looks at each job once.
    round: u64,
    /// The open job (None once the caller closed it).
    job: Option<Job>,
    quit: bool,
}

struct Shared {
    state: Mutex<State>,
    go: Condvar,
    /// Workers inside the current job (entered under the lock while it was open).
    inside: AtomicUsize,
    /// Workers that joined the current job (the status line's thread count).
    joined: AtomicUsize,
}

pub struct Pool {
    shared: Arc<Shared>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Pool {
    /// The workers, one per core in `cores` (core numbers, 1 and 2 on the Vita).
    pub fn new(cores: &[u8]) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { round: 0, job: None, quit: false }),
            go: Condvar::new(),
            inside: AtomicUsize::new(0),
            joined: AtomicUsize::new(0),
        });
        let workers = cores
            .iter()
            .filter_map(|&core| {
                let s = shared.clone();
                std::thread::Builder::new()
                    .name(format!("fx-worker{core}"))
                    // std's default is 2 MiB a thread from the system's few MiB; the element update needs little.
                    .stack_size(256 << 10)
                    .spawn(move || {
                        crate::vita::sys::pin(&format!("fx-worker{core}"), 1 << core);
                        let r = unsafe { sceKernelChangeThreadPriority(0, PRIORITY) };
                        log::info!("thread fx-worker{core}: priority {PRIORITY} (result {r:#x})");
                        worker(&s, core as usize);
                    })
                    .map_err(|e| log::warn!("fx worker for core {core} not started: {e}"))
                    .ok()
            })
            .collect();
        Pool { shared, workers }
    }

    /// Runs `f` on the caller (as `f(0)`) and on whichever workers join while it runs (`f(1)`, `f(2)`: their core);
    /// returns once the caller is done and no worker is inside. The threads that ran it (the caller included).
    pub fn broadcast(&self, f: &(dyn Fn(usize) + Sync)) -> usize {
        if self.workers.is_empty() {
            f(0);
            return 1;
        }
        // SAFETY: the lifetime is erased only while the job is open or a worker is inside it (waited for below).
        let job =
            Job(unsafe { std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const (dyn Fn(usize) + Sync)>(f) });
        self.shared.joined.store(0, Ordering::Relaxed);
        {
            let mut st = self.shared.state.lock().unwrap();
            st.round = st.round.wrapping_add(1);
            st.job = Some(job);
            self.shared.go.notify_all();
        }
        f(0);
        // Closed: a worker waking from now on finds no job. One that entered before (under the lock, so counted
        // already) is finishing at most its last chunk.
        self.shared.state.lock().unwrap().job = None;
        // A short spin, then short sleeps: no signal from a worker is needed (build 146's wait for one never ended on
        // the console), and a sleeping caller leaves the bus to the workers.
        let mut spins = 0u32;
        while self.shared.inside.load(Ordering::Acquire) > 0 {
            spins += 1;
            if spins < 32 {
                std::hint::spin_loop();
            } else {
                std::thread::sleep(std::time::Duration::from_micros(20));
            }
        }
        1 + self.shared.joined.load(Ordering::Relaxed)
    }
}

fn worker(s: &Shared, me: usize) {
    let mut seen = 0u64;
    loop {
        let job = {
            let mut st = s.state.lock().unwrap();
            while st.round == seen && !st.quit {
                st = s.go.wait(st).unwrap();
            }
            if st.quit {
                return;
            }
            seen = st.round;
            if st.job.is_some() {
                s.inside.fetch_add(1, Ordering::AcqRel);
                s.joined.fetch_add(1, Ordering::Relaxed);
            }
            st.job
        };
        if let Some(Job(f)) = job {
            // SAFETY: the caller waits for `inside` to reach 0 before the closure goes away.
            unsafe { (*f)(me) };
            s.inside.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().quit = true;
        self.shared.go.notify_all();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}
