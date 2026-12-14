//! Remote control for testing: a PC on the LAN sends Lua to the running client and gets the answers back. The Lua
//! runs in its own script host (vita/script.rs) with the same API as scripts (game, chat, events, test), so a test
//! can be driven step by step from the PC, its values read as they come, and its files fetched while the game runs
//! (VitaShell's FTP is closed then).
//!
//! OFF unless `ux0:data/vana-client/remote.txt` exists: its first line is the token a client must send first.
//! Deleting the file turns it off from the next start; the debug menu's row closes it for the session.
//!
//! Protocol (TCP, port PORT, one client at a time): JSON lines both ways. The client's first line is
//! `{"token": "..."}`, then requests, each with an `id` the answer repeats:
//! - `{"id": 1, "lua": "return game.player()"}`: a chunk run as a coroutine (it may sleep; several may run at once);
//!   answer `{"id": 1, "ok": true, "result": <its return values as JSON>}` or `{"id": 1, "ok": false, "error": "..."}`.
//! - `{"id": 2, "get": "logs/run_095_shot_1.png"}`: a file under logs/ or scripts/; answer `{"id": 2, "ok": true,
//!   "size": N}` and then N raw bytes.
//! - `{"id": 3, "put": "scripts/x.lua", "size": N}` and then N raw bytes: a file into scripts/ (only there).
//! - `{"id": 4, "tail": true}` / `false`: every log line from now on comes as `{"log": "..."}`.
//!
//! Lines the Lua prints come as `{"print": "..."}`. The PC side is tools/vremote.py (outside the repo).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

pub const PORT: u16 = 7780;
/// A file sent either way at most (a screenshot is ~1 MiB).
const FILE_MAX: u64 = 8 << 20;

/// A request for the main thread.
pub enum Req {
    Lua { id: u64, src: String },
}

/// What goes back to the client (its writer thread sends them in order).
pub enum Out {
    Line(String),
    /// A header line, then raw bytes.
    Bytes(String, Vec<u8>),
}

pub struct Server {
    rx: Receiver<Req>,
    /// The connected client's writer, if one is.
    out: Arc<Mutex<Option<Sender<Out>>>>,
    /// Closed from the debug menu: no client is served from then on (the listener thread stays, refusing).
    closed: Arc<AtomicBool>,
}

/// The token from remote.txt, or None (remote control off).
pub fn token() -> Option<String> {
    let t = std::fs::read_to_string(Path::new(super::ROOT).join("remote.txt")).ok()?;
    let t = t.lines().next()?.trim().to_string();
    (t.len() >= 8).then_some(t).or_else(|| {
        log::warn!("remote: remote.txt's token is shorter than 8 characters: remote control stays off");
        None
    })
}

impl Server {
    /// Listens if remote.txt holds a token; None (logged) otherwise or if the port can't be had.
    pub fn start() -> Option<Server> {
        let token = token()?;
        let listener = match TcpListener::bind(("0.0.0.0", PORT)) {
            Ok(l) => l,
            Err(e) => {
                log::warn!("remote: can't listen on port {PORT}: {e}");
                return None;
            }
        };
        let (tx, rx) = channel();
        let out: Arc<Mutex<Option<Sender<Out>>>> = Arc::new(Mutex::new(None));
        let out2 = out.clone();
        let closed = Arc::new(AtomicBool::new(false));
        let closed2 = closed.clone();
        let spawned = std::thread::Builder::new().name("remote".into()).stack_size(64 << 10).spawn(move || {
            super::sys::pin("remote", 0b110);
            // After a standby the listening socket fails every accept (26,591 log lines in console run 139): then
            // drop it and listen afresh, every 5 s until that works, logging once per failure kind.
            let mut listener = Some(listener);
            let mut said = String::new();
            loop {
                let Some(l) = listener.as_ref() else {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    match TcpListener::bind(("0.0.0.0", PORT)) {
                        Ok(l) => {
                            log::info!("remote: listening on port {PORT} again");
                            said.clear();
                            listener = Some(l);
                        }
                        Err(e) => {
                            let m = format!("remote: can't listen on port {PORT} again yet: {e}");
                            if m != said {
                                log::warn!("{m}");
                                said = m;
                            }
                        }
                    }
                    continue;
                };
                match l.accept() {
                    Ok((s, _)) if !closed2.load(Ordering::Relaxed) => serve(s, &token, &tx, &out2, &closed2),
                    Ok(_) => {}
                    Err(e) => {
                        log::warn!("remote: accept: {e}; listening afresh");
                        listener = None;
                    }
                }
                *out2.lock().unwrap_or_else(|e| e.into_inner()) = None;
                *super::LOG_TAP.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        });
        if let Err(e) = spawned {
            log::warn!("remote: no thread: {e}");
            return None;
        }
        log::info!("remote: listening on port {PORT} (remote.txt present)");
        Some(Server { rx, out, closed })
    }

    /// No client from now on (this session); the one connected goes after its next request.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        *self.out.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *super::LOG_TAP.lock().unwrap_or_else(|e| e.into_inner()) = None;
        log::info!("remote: closed for this session");
    }

    pub fn poll(&self) -> Vec<Req> {
        self.rx.try_iter().collect()
    }

    /// A JSON line to the client, if one is connected.
    pub fn send(&self, v: serde_json::Value) {
        if let Some(o) = self.out.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = o.send(Out::Line(v.to_string()));
        }
    }
}

/// `rel` under ROOT, inside one of `dirs`, with no way out (no "..", no root, no drive).
fn path_in(rel: &str, dirs: &[&str]) -> Option<PathBuf> {
    let p = Path::new(rel);
    if !p.components().all(|c| matches!(c, Component::Normal(_))) || rel.contains(':') {
        return None;
    }
    let first = p.components().next()?.as_os_str().to_str()?;
    dirs.contains(&first).then(|| Path::new(super::ROOT).join(p))
}

/// One client, until it goes: the token, then requests. Lua goes to the main thread; files are read and written
/// here, off it.
fn serve(s: TcpStream, token: &str, tx: &Sender<Req>, out: &Arc<Mutex<Option<Sender<Out>>>>, closed: &AtomicBool) {
    let peer = s.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let _ = s.set_nodelay(true);
    let Ok(mut w) = s.try_clone() else { return };
    let mut r = BufReader::new(s);
    let mut line = String::new();
    if r.read_line(&mut line).is_err()
        || serde_json::from_str::<serde_json::Value>(&line).ok().and_then(|v| v["token"].as_str().map(str::to_string))
            != Some(token.to_string())
    {
        log::warn!("remote: {peer}: wrong or no token, closed");
        let _ = w.write_all(b"{\"ok\":false,\"error\":\"token\"}\n");
        return;
    }
    log::info!("remote: {peer} connected");
    let (otx, orx) = channel::<Out>();
    let writer = std::thread::Builder::new().name("remote-out".into()).stack_size(64 << 10).spawn(move || {
        super::sys::pin("remote-out", 0b110);
        for o in orx {
            let ok = match o {
                Out::Line(l) => w.write_all(l.as_bytes()).and_then(|_| w.write_all(b"\n")),
                Out::Bytes(h, b) => {
                    w.write_all(h.as_bytes()).and_then(|_| w.write_all(b"\n")).and_then(|_| w.write_all(&b))
                }
            };
            if ok.is_err() {
                break;
            }
        }
        let _ = w.shutdown(std::net::Shutdown::Both);
    });
    if writer.is_err() {
        log::warn!("remote: no writer thread");
        return;
    }
    *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(otx.clone());
    let reply = |v: serde_json::Value| {
        let _ = otx.send(Out::Line(v.to_string()));
    };
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if closed.load(Ordering::Relaxed) => break,
            Ok(_) => {}
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            reply(serde_json::json!({"ok": false, "error": "not a JSON line"}));
            continue;
        };
        let id = v["id"].as_u64().unwrap_or(0);
        if let Some(src) = v["lua"].as_str() {
            let _ = tx.send(Req::Lua { id, src: src.to_string() });
        } else if let Some(rel) = v["get"].as_str() {
            match path_in(rel, &["logs", "scripts"]).map(|p| (std::fs::metadata(&p), p)) {
                Some((Ok(m), p)) if m.len() <= FILE_MAX => match std::fs::read(&p) {
                    Ok(b) => {
                        let h = serde_json::json!({"id": id, "ok": true, "size": b.len()}).to_string();
                        let _ = otx.send(Out::Bytes(h, b));
                    }
                    Err(e) => reply(serde_json::json!({"id": id, "ok": false, "error": e.to_string()})),
                },
                Some((Ok(_), _)) => reply(serde_json::json!({"id": id, "ok": false, "error": "file too big"})),
                Some((Err(e), _)) => reply(serde_json::json!({"id": id, "ok": false, "error": e.to_string()})),
                None => {
                    reply(serde_json::json!({"id": id, "ok": false, "error": "only files under logs/ or scripts/"}))
                }
            }
        } else if let Some(rel) = v["put"].as_str() {
            let size = v["size"].as_u64().unwrap_or(0);
            if size > FILE_MAX {
                reply(serde_json::json!({"id": id, "ok": false, "error": "file too big"}));
                break;
            }
            let mut b = vec![0u8; size as usize];
            if r.read_exact(&mut b).is_err() {
                break;
            }
            let res = match path_in(rel, &["scripts"]) {
                Some(p) => {
                    let _ = std::fs::create_dir_all(p.parent().unwrap_or(Path::new(super::ROOT)));
                    std::fs::write(&p, &b).map_err(|e| e.to_string())
                }
                None => Err("only into scripts/".to_string()),
            };
            match res {
                Ok(()) => {
                    log::info!("remote: wrote {rel} ({size} bytes)");
                    reply(serde_json::json!({"id": id, "ok": true}))
                }
                Err(e) => reply(serde_json::json!({"id": id, "ok": false, "error": e})),
            }
        } else if let Some(on) = v["tail"].as_bool() {
            *super::LOG_TAP.lock().unwrap_or_else(|e| e.into_inner()) = on.then(|| {
                let (ltx, lrx) = channel::<String>();
                let o = otx.clone();
                // Log lines as {"log": ...} on the writer; ends when the tap is replaced or the client goes.
                let _ = std::thread::Builder::new().name("remote-log".into()).stack_size(32 << 10).spawn(move || {
                    for l in lrx {
                        if o.send(Out::Line(serde_json::json!({"log": l.trim_end()}).to_string())).is_err() {
                            break;
                        }
                    }
                });
                ltx
            });
            reply(serde_json::json!({"id": id, "ok": true}));
        } else {
            reply(serde_json::json!({"id": id, "ok": false, "error": "no lua / get / put / tail"}));
        }
    }
    log::info!("remote: {peer} gone");
}
