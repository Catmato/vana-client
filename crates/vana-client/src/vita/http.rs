//! A small HTTP/1.1 client for the installer (vita/install.rs): GET, whole or a byte range, over plain TCP or TLS
//! (rustls with the public authorities, TLS 1.2 or 1.3), following redirects, with one kept-alive connection reused
//! while the same server is asked again. The desktop uses ureq, which doesn't build for the Vita.

use anyhow::{Context, Result, anyhow, bail};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Who asks: the client by name, as the desktop's downloads say.
const AGENT: &str = concat!("vana-client/", env!("CARGO_PKG_VERSION"));
const REDIRECTS: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(30);

/// A parsed http:// or https:// address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// From the first '/', query included; spaces encoded.
    pub path: String,
}

impl Url {
    pub fn parse(s: &str) -> Result<Url> {
        let s = s.trim();
        let (tls, rest) = if let Some(r) = strip_ci(s, "https://") {
            (true, r)
        } else if let Some(r) = strip_ci(s, "http://") {
            (false, r)
        } else {
            bail!("the address must start with http:// or https://");
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        if authority.contains('@') {
            bail!("addresses with a user name or password are not supported");
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().map_err(|_| anyhow!("{p:?} is not a port number"))?),
            None => (authority, if tls { 443 } else { 80 }),
        };
        if host.is_empty() {
            bail!("the address has no server name");
        }
        let path = path.split('#').next().unwrap_or("/").replace(' ', "%20");
        Ok(Url { tls, host: host.to_ascii_lowercase(), port, path })
    }

    /// The address of `name` in the same folder as this one (`name` may hold '/').
    pub fn sibling(&self, name: &str) -> Url {
        let dir = match self.path.rfind('/') {
            Some(i) => &self.path[..=i],
            None => "/",
        };
        Url { path: format!("{dir}{}", name.replace(' ', "%20")), ..self.clone() }
    }

    /// The last part of the path, decoded enough to compare file names.
    pub fn file_name(&self) -> String {
        let p = self.path.split('?').next().unwrap_or("");
        p.rsplit('/').next().unwrap_or("").replace("%20", " ")
    }

    fn resolve(&self, location: &str) -> Result<Url> {
        if location.contains("://") {
            Url::parse(location)
        } else if location.starts_with('/') {
            Ok(Url { path: location.replace(' ', "%20"), ..self.clone() })
        } else {
            Ok(self.sibling(location))
        }
    }
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let default = if self.tls { 443 } else { 80 };
        let scheme = if self.tls { "https" } else { "http" };
        if self.port == default {
            write!(f, "{scheme}://{}{}", self.host, self.path)
        } else {
            write!(f, "{scheme}://{}:{}{}", self.host, self.port, self.path)
        }
    }
}

fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)).then(|| &s[prefix.len()..])
}

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    static MADE: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    if let Some(c) = MADE.get() {
        return Ok(c.clone());
    }
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(MADE.get_or_init(|| Arc::new(cfg)).clone())
}

struct Conn {
    key: (bool, String, u16),
    r: BufReader<Box<dyn Stream>>,
}

/// The socket's receive buffer, asked for before the connect so the TCP window can open that far: the largest of
/// these the system grants. Its default (64 KB) held a LAN download to 0.5 MB/s with ~100 ms round trips over Wi-Fi
/// (console run 413; FTP did 1.74 MB/s); 1 MiB is refused ("No buffer space", run 414).
const RECV_BUFFERS: [usize; 4] = [512 << 10, 256 << 10, 192 << 10, 128 << 10];

fn tcp(host: &str, port: u16) -> io::Result<std::net::TcpStream> {
    let addr = std::net::ToSocketAddrs::to_socket_addrs(&(resolve(host)?, port))?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{host} has no address")))?;
    let sock = socket2::Socket::new(socket2::Domain::for_address(addr), socket2::Type::STREAM, None)?;
    let _ = RECV_BUFFERS.iter().find(|&&n| sock.set_recv_buffer_size(n).is_ok());
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        log::info!("http: receive buffer {} bytes", sock.recv_buffer_size().unwrap_or(0));
    }
    sock.connect_timeout(&addr.into(), Duration::from_secs(10))
        .or_else(|e| if e.kind() == io::ErrorKind::WouldBlock { sock.connect(&addr.into()) } else { Err(e) })?;
    Ok(sock.into())
}

#[cfg(target_os = "vita")]
fn resolve(host: &str) -> io::Result<std::net::Ipv4Addr> {
    super::dns::resolve(host)
}

#[cfg(not(target_os = "vita"))]
fn resolve(host: &str) -> io::Result<std::net::IpAddr> {
    std::net::ToSocketAddrs::to_socket_addrs(&(host, 0))?
        .next()
        .map(|a| a.ip())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{host} has no address")))
}

fn connect(url: &Url) -> Result<Conn> {
    let tcp = tcp(&url.host, url.port).with_context(|| format!("connecting to {}", url.host))?;
    tcp.set_read_timeout(Some(TIMEOUT))?;
    tcp.set_write_timeout(Some(TIMEOUT))?;
    let s: Box<dyn Stream> = if url.tls {
        let name = rustls::pki_types::ServerName::try_from(url.host.clone())
            .map_err(|_| anyhow!("{} is not a server name", url.host))?;
        let conn = rustls::ClientConnection::new(tls_config()?, name)?;
        Box::new(rustls::StreamOwned::new(conn, tcp))
    } else {
        Box::new(tcp)
    };
    Ok(Conn { key: (url.tls, url.host.clone(), url.port), r: BufReader::with_capacity(64 << 10, s) })
}

/// Requests made from one place in turn: the connection is kept while the server allows it. Clones share it.
#[derive(Default, Clone)]
pub struct Client {
    idle: Arc<Mutex<Option<Conn>>>,
}

/// An answer's head.
#[derive(Debug, Clone)]
pub struct Head {
    pub status: u16,
    /// The body's length (Content-Length), when given.
    pub length: Option<u64>,
    /// Content-Range's total, on a 206.
    pub total: Option<u64>,
    /// The address that answered (after redirects).
    pub url: Url,
}

/// An answer's body; dropping it after reading to its end gives the connection back to the client.
pub struct Body {
    client: Client,
    conn: Option<Conn>,
    left: Left,
    keep: bool,
}

enum Left {
    Bytes(u64),
    Chunked { in_chunk: u64, done: bool },
    UntilClose,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(c) = self.conn.as_mut() else { return Ok(0) };
        let n = match &mut self.left {
            Left::Bytes(0) => 0,
            Left::Bytes(left) => {
                let want = buf.len().min(*left as usize);
                let n = c.r.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection early"));
                }
                *left -= n as u64;
                n
            }
            Left::Chunked { done: true, .. } => 0,
            Left::Chunked { in_chunk, done } => {
                if *in_chunk == 0 {
                    let mut line = String::new();
                    c.r.read_line(&mut line)?;
                    if line.trim().is_empty() {
                        line.clear();
                        c.r.read_line(&mut line)?;
                    }
                    let size = u64::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a bad chunk size"))?;
                    if size == 0 {
                        // Trailers to the empty line.
                        loop {
                            line.clear();
                            if c.r.read_line(&mut line)? == 0 || line.trim().is_empty() {
                                break;
                            }
                        }
                        *done = true;
                        return Ok(0);
                    }
                    *in_chunk = size;
                }
                let want = buf.len().min(*in_chunk as usize);
                let n = c.r.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection early"));
                }
                *in_chunk -= n as u64;
                n
            }
            Left::UntilClose => c.r.read(buf)?,
        };
        if n == 0 {
            self.finish();
        }
        Ok(n)
    }
}

impl Body {
    fn finish(&mut self) {
        let ended = matches!(self.left, Left::Bytes(0) | Left::Chunked { done: true, .. });
        if let Some(c) = self.conn.take()
            && ended
            && self.keep
        {
            *self.client.idle.lock().unwrap() = Some(c);
        }
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        self.finish();
    }
}

impl Client {
    /// GET `url`, bytes `range` (start, inclusive end; None = to the end) or all of it. A status other than 200 /
    /// 206 is an error naming it; a range asked for and answered 200 is an error too (the server ignores ranges).
    pub fn get(&self, url: &Url, range: Option<(u64, Option<u64>)>) -> Result<(Head, Body)> {
        let mut url = url.clone();
        for _ in 0..=REDIRECTS {
            let (head, conn, left, keep, location) = self.request(&url, range)?;
            if let Some(loc) = location.filter(|_| matches!(head.status, 301 | 302 | 303 | 307 | 308)) {
                let next = url.resolve(&loc)?;
                log::info!("http: {url} moved to {next}");
                // The redirect's own body, if short, is read so the connection stays usable.
                let mut body = Body { client: self.clone(), conn: Some(conn), left, keep };
                let _ = io::copy(&mut (&mut body).take(64 << 10), &mut io::sink());
                drop(body);
                url = next;
                continue;
            }
            match (head.status, range) {
                (206, Some(_)) | (200, None) => {}
                (200, Some((0, None))) => {}
                (200, Some(_)) => bail!("{url}: the server does not answer byte ranges (it sent the whole file)"),
                (404, _) => bail!("{url}: not found (404)"),
                (403, _) => bail!("{url}: the server refused it (403 Forbidden)"),
                (s, _) => bail!("{url}: the server answered {s}"),
            }
            return Ok((head, Body { client: self.clone(), conn: Some(conn), left, keep }));
        }
        bail!("{url}: too many redirects")
    }

    /// A whole small answer as bytes (at most `max`).
    pub fn get_bytes(&self, url: &Url, range: Option<(u64, Option<u64>)>, max: usize) -> Result<Vec<u8>> {
        let (_, body) = self.get(url, range)?;
        let mut out = Vec::new();
        body.take(max as u64 + 1).read_to_end(&mut out)?;
        if out.len() > max {
            bail!("{url}: the answer is larger than {max} bytes");
        }
        Ok(out)
    }

    /// The file's size without its bytes: a one-byte range's Content-Range total, else the length of a whole GET
    /// (closed unread).
    pub fn size(&self, url: &Url) -> Result<u64> {
        let (head, body) = self.get(url, Some((0, Some(0))))?;
        let n = head.total.or(head.length).ok_or_else(|| anyhow!("{url}: the server gave no length"))?;
        drop(body);
        Ok(n)
    }

    fn request(
        &self,
        url: &Url,
        range: Option<(u64, Option<u64>)>,
    ) -> Result<(Head, Conn, Left, bool, Option<String>)> {
        let key = (url.tls, url.host.clone(), url.port);
        // A kept connection the server may have closed meanwhile: on a failure there, one fresh try.
        let reused = self.idle.lock().unwrap().take().filter(|c| c.key == key);
        let attempts: Vec<Option<Conn>> = match reused {
            Some(c) => vec![Some(c), None],
            None => vec![None],
        };
        let mut last = None;
        for c in attempts {
            let fresh = c.is_none();
            let mut conn = match c {
                Some(c) => c,
                None => connect(url)?,
            };
            match exchange(&mut conn, url, range) {
                Ok((head, left, keep, location)) => return Ok((head, conn, left, keep, location)),
                Err(e) if !fresh => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow!("{url}: no answer")))
    }
}

fn exchange(c: &mut Conn, url: &Url, range: Option<(u64, Option<u64>)>) -> Result<(Head, Left, bool, Option<String>)> {
    let mut req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {AGENT}\r\nAccept: */*\r\nConnection: keep-alive\r\n",
        url.path,
        if url.port == if url.tls { 443 } else { 80 } {
            url.host.clone()
        } else {
            format!("{}:{}", url.host, url.port)
        }
    );
    if let Some((a, b)) = range {
        match b {
            Some(b) => req += &format!("Range: bytes={a}-{b}\r\n"),
            None => req += &format!("Range: bytes={a}-\r\n"),
        }
    }
    req += "\r\n";
    c.r.get_mut().write_all(req.as_bytes())?;
    c.r.get_mut().flush()?;
    let mut line = String::new();
    if c.r.read_line(&mut line)? == 0 {
        bail!("{url}: the connection closed before an answer");
    }
    let mut parts = line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        bail!("{url}: not an HTTP answer");
    }
    let status: u16 = parts.next().and_then(|s| s.parse().ok()).ok_or_else(|| anyhow!("{url}: a bad status line"))?;
    let mut keep = version != "HTTP/1.0";
    let (mut length, mut total, mut chunked, mut location) = (None, None, false, None);
    loop {
        line.clear();
        if c.r.read_line(&mut line)? == 0 {
            bail!("{url}: the connection closed inside the answer's head");
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = v.parse::<u64>().ok(),
            "content-range" => total = v.rsplit('/').next().and_then(|t| t.parse::<u64>().ok()),
            "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
            "connection" => {
                let v = v.to_ascii_lowercase();
                if v.contains("close") {
                    keep = false;
                } else if v.contains("keep-alive") {
                    keep = true;
                }
            }
            "location" => location = Some(v.to_string()),
            _ => {}
        }
    }
    let left = if chunked {
        Left::Chunked { in_chunk: 0, done: false }
    } else if let Some(n) = length {
        Left::Bytes(n)
    } else if status == 204 || status == 304 {
        Left::Bytes(0)
    } else {
        keep = false;
        Left::UntilClose
    };
    Ok((Head { status, length: if chunked { None } else { length }, total, url: url.clone() }, left, keep, location))
}

#[cfg(test)]
mod tests {
    use super::Url;

    #[test]
    fn urls() {
        let u = Url::parse("HTTPS://Example.com/ffxi/FFXIFullSetup_US/FFXISetup.exe").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port), (true, "example.com", 443));
        assert_eq!(u.file_name(), "FFXISetup.exe");
        assert_eq!(
            u.sibling("FINAL_FANTASY_XI/data1.cab").to_string(),
            "https://example.com/ffxi/FFXIFullSetup_US/FINAL_FANTASY_XI/data1.cab"
        );
        let u = Url::parse("http://10.0.0.2:8080/a b/x.part1.exe").unwrap();
        assert_eq!((u.port, u.path.as_str()), (8080, "/a%20b/x.part1.exe"));
        assert_eq!(u.file_name(), "x.part1.exe");
        assert!(Url::parse("ftp://x/y").is_err());
        assert!(Url::parse("https:///y").is_err());
    }
}
