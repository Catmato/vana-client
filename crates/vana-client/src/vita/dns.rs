//! Host names to addresses on the Vita. std's lookup (newlib's getaddrinfo) answers every name with "No address
//! associated with hostname", so names go to the system's resolver (sceNetResolverStartNtoa) instead; the answers
//! are kept for the run. IPv4 only, as the Vita's network is. When the system's DNS servers give no answer (a console
//! set to a dead one), the client asks 1.1.1.1, then 8.8.8.8, itself (plain UDP queries).

use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

unsafe extern "C" {
    fn sceNetResolverCreate(name: *const core::ffi::c_char, param: *mut core::ffi::c_void, flags: i32) -> i32;
    fn sceNetResolverStartNtoa(
        rid: i32,
        hostname: *const core::ffi::c_char,
        addr: *mut u32,
        timeout: i32,
        retry: i32,
        flags: i32,
    ) -> i32;
    fn sceNetResolverDestroy(rid: i32) -> i32;
    fn sceNetCtlInetGetInfo(code: i32, info: *mut [u8; 0x100]) -> i32;
    /// newlib's network start (vitanet.c): loads the NET module, sceNetInit, sceNetCtlInit; once, safe to repeat.
    /// Sockets and newlib's lookups call it themselves; the resolver calls below don't, so on a fresh install (the
    /// download's lookup the first network use) the module was not loaded yet and the call jumped to address 0.
    fn _vita_net_init();
}

/// The console's DNS servers (Settings > Network), for a lookup that failed: a console set to a dead DNS server
/// (often done to block system updates) answers every name with a timeout.
fn dns_servers() -> String {
    let get = |code| {
        let mut info = [0u8; 0x100];
        let r = unsafe { sceNetCtlInetGetInfo(code, &mut info) };
        if r < 0 {
            return format!("(0x{:08x})", r as u32);
        }
        let n = info.iter().position(|&b| b == 0).unwrap_or(16).min(16);
        String::from_utf8_lossy(&info[..n]).into_owned()
    };
    // SCE_NETCTL_INFO_GET_PRIMARY_DNS / SECONDARY_DNS.
    format!("{} and {}", get(18), get(19))
}

static CACHE: Mutex<Option<HashMap<String, Ipv4Addr>>> = Mutex::new(None);

/// `host`'s address: a dotted address as it is, else the resolver's answer (kept for the run).
pub fn resolve(host: &str) -> io::Result<Ipv4Addr> {
    unsafe { _vita_net_init() };
    if let Ok(a) = host.parse::<Ipv4Addr>() {
        return Ok(a);
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(Ipv4Addr::LOCALHOST);
    }
    let key = host.to_ascii_lowercase();
    if let Some(a) = CACHE.lock().unwrap().as_ref().and_then(|c| c.get(&key)) {
        return Ok(*a);
    }
    let started = std::time::Instant::now();
    let a = if SYSTEM_DEAD.load(Ordering::Relaxed) {
        None
    } else {
        // The system's resolver on a thread: one that hasn't answered in SYSTEM_WAIT is left to finish alone while
        // the fallback servers are asked (a dead server takes ~30 s to time out).
        let (tx, rx) = std::sync::mpsc::channel();
        let name = host.to_string();
        let asked = std::thread::Builder::new().name("dns".into()).stack_size(64 << 10).spawn(move || {
            let _ = tx.send(system(&name));
        });
        let got = match asked {
            // 0: no answer yet (not counted as a dead server: a slow one may answer next time).
            Ok(_) => rx.recv_timeout(SYSTEM_WAIT).unwrap_or(Err(0)),
            Err(_) => system(host),
        };
        match got {
            Ok(a) => Some(a),
            Err(r) => {
                let servers = dns_servers();
                let why = if r == 0 { "no answer yet".to_string() } else { format!("no answer (0x{r:08x})") };
                log::warn!(
                    "dns: {host}: the system's DNS ({servers}) gave {why} in {} ms: asking {}",
                    started.elapsed().as_millis(),
                    FALLBACK.map(|s| s.to_string()).join(", then ")
                );
                // A dead DNS server answers nothing: the rest of the run asks the fallback servers at once.
                if r & 0xff == 0xe2 {
                    SYSTEM_DEAD.store(true, Ordering::Relaxed);
                }
                None
            }
        }
    };
    let a = match a {
        Some(a) => a,
        None => fallback(host).map_err(|e| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{host}: no address found (system DNS {}; {e})", dns_servers()),
            )
        })?,
    };
    log::info!("dns: {host} is {a} ({} ms)", started.elapsed().as_millis());
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, a);
    Ok(a)
}

/// The system's resolver (Settings > Network's DNS servers); the error code when it gives no answer.
fn system(host: &str) -> Result<Ipv4Addr, u32> {
    let name = CString::new(host).map_err(|_| 0u32)?;
    let tag = c"vana-dns";
    let rid = unsafe { sceNetResolverCreate(tag.as_ptr(), std::ptr::null_mut(), 0) };
    if rid < 0 {
        return Err(rid as u32);
    }
    let mut addr = 0u32;
    // Timeout and retries 0: the system's defaults (newlib's gethostbyname passes the same; ~30 s for a dead
    // server, run 419).
    let r = unsafe { sceNetResolverStartNtoa(rid, name.as_ptr(), &mut addr, 0, 0, 0) };
    unsafe { sceNetResolverDestroy(rid) };
    if r < 0 {
        return Err(r as u32);
    }
    // s_addr is in network order: its bytes in memory are the address's.
    Ok(Ipv4Addr::from(addr.to_ne_bytes()))
}

/// Public DNS servers asked when the system's give no answer (user's choice): Cloudflare, then Google.
const FALLBACK: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)];

/// How long the system's resolver has before the fallback servers are asked too.
const SYSTEM_WAIT: Duration = Duration::from_secs(3);

/// The system's DNS servers timed out once this run: they are not asked again.
static SYSTEM_DEAD: AtomicBool = AtomicBool::new(false);

/// `host`'s first IPv4 address from the fallback servers (one UDP query each, two tries, 2 s each).
fn fallback(host: &str) -> io::Result<Ipv4Addr> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let query = query(host, (nanos >> 4) as u16)?;
    let id = u16::from_be_bytes([query[0], query[1]]);
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut last = io::Error::new(io::ErrorKind::TimedOut, "no fallback server answered");
    for _ in 0..2 {
        for server in FALLBACK {
            if let Err(e) = sock.send_to(&query, (server, 53)) {
                last = e;
                continue;
            }
            let mut buf = [0u8; 1500];
            let until = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < until {
                let n = match sock.recv_from(&mut buf) {
                    Ok((n, from)) if from.ip() == std::net::IpAddr::V4(server) => n,
                    Ok(_) => continue,
                    Err(e) => {
                        last = e;
                        break;
                    }
                };
                match answer(&buf[..n], id) {
                    Ok(Some(a)) => {
                        log::info!("dns: {host} answered by {server}");
                        return Ok(a);
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        last = io::Error::new(io::ErrorKind::NotFound, format!("{server}: {e}"));
                        break;
                    }
                }
            }
        }
    }
    Err(last)
}

/// A DNS query for `host`'s A record (RFC 1035: header, one question, recursion wanted).
fn query(host: &str, id: u16) -> io::Result<Vec<u8>> {
    let mut q = Vec::with_capacity(18 + host.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{host}: not a host name")));
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    Ok(q)
}

/// The first A record of a reply to query `id`: None for another query's reply, an error for a refusal or none.
fn answer(r: &[u8], id: u16) -> Result<Option<Ipv4Addr>, String> {
    if r.len() < 12 || u16::from_be_bytes([r[0], r[1]]) != id || r[2] & 0x80 == 0 {
        return Ok(None);
    }
    let rcode = r[3] & 0x0f;
    if rcode != 0 {
        return Err(if rcode == 3 { "no such name".into() } else { format!("refused (code {rcode})") });
    }
    let (qd, an) = (u16::from_be_bytes([r[4], r[5]]), u16::from_be_bytes([r[6], r[7]]));
    let mut at = 12;
    let skip_name = |mut at: usize| -> Result<usize, String> {
        loop {
            let len = *r.get(at).ok_or("short reply")? as usize;
            match len {
                0 => return Ok(at + 1),
                l if l & 0xc0 == 0xc0 => return Ok(at + 2),
                l => at += 1 + l,
            }
        }
    };
    for _ in 0..qd {
        at = skip_name(at)? + 4;
    }
    for _ in 0..an {
        at = skip_name(at)?;
        let head = r.get(at..at + 10).ok_or("short reply")?;
        let (kind, class) = (u16::from_be_bytes([head[0], head[1]]), u16::from_be_bytes([head[2], head[3]]));
        let len = u16::from_be_bytes([head[8], head[9]]) as usize;
        let data = r.get(at + 10..at + 10 + len).ok_or("short reply")?;
        if kind == 1 && class == 1 && len == 4 {
            return Ok(Some(Ipv4Addr::new(data[0], data[1], data[2], data[3])));
        }
        at += 10 + len;
    }
    Err("no address in the reply".into())
}

/// The socket addresses to try for `host:port` (std's ToSocketAddrs, through the resolver above).
pub fn addrs(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok(vec![SocketAddr::V4(SocketAddrV4::new(resolve(host)?, port))])
}
