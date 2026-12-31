//! Host names to addresses on the Vita. std's lookup (newlib's getaddrinfo) answers every name with "No address
//! associated with hostname", so names go to the system's resolver (sceNetResolverStartNtoa) instead; the answers
//! are kept for the run. IPv4 only, as the Vita's network is.

use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Mutex;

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
    let name = CString::new(host).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a NUL in the host"))?;
    let tag = c"vana-dns";
    let started = std::time::Instant::now();
    let rid = unsafe { sceNetResolverCreate(tag.as_ptr(), std::ptr::null_mut(), 0) };
    if rid < 0 {
        return Err(io::Error::other(format!("the resolver did not start (0x{:08x})", rid as u32)));
    }
    let mut addr = 0u32;
    // Timeout and retries 0: the system's defaults (newlib's gethostbyname passes the same).
    let r = unsafe { sceNetResolverStartNtoa(rid, name.as_ptr(), &mut addr, 0, 0, 0) };
    unsafe { sceNetResolverDestroy(rid) };
    if r < 0 {
        let servers = dns_servers();
        log::warn!(
            "dns: {host}: no answer (0x{:08x}) in {} ms; DNS servers {servers}",
            r as u32,
            started.elapsed().as_millis()
        );
        let why = if r as u32 & 0xff == 0xe2 {
            format!(": the DNS servers ({servers}) did not answer")
        } else {
            String::new()
        };
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{host}: no address found (0x{:08x}){why}", r as u32),
        ));
    }
    // s_addr is in network order: its bytes in memory are the address's.
    let a = Ipv4Addr::from(addr.to_ne_bytes());
    log::info!("dns: {host} is {a} ({} ms)", started.elapsed().as_millis());
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, a);
    Ok(a)
}

/// The socket addresses to try for `host:port` (std's ToSocketAddrs, through the resolver above).
pub fn addrs(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok(vec![SocketAddr::V4(SocketAddrV4::new(resolve(host)?, port))])
}
