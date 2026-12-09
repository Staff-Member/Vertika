//! Off-screen Microsoft Edge session resolver for Cloudflare / Turnstile challenges.
//!
//! Spawns Edge off-screen with a dedicated ephemeral profile and remote debugging port,
//! connects via WebSocket Chrome DevTools Protocol (CDP), and extracts `cf_clearance`
//! and session cookies along with the browser's User-Agent string.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::NetError;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowserSession {
    pub cookie_header: String,
    pub user_agent: String,
    pub created_at: u64,
}

pub fn find_edge() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ];
        for p in candidates {
            let path = std::path::Path::new(p);
            if path.exists() {
                return Some(path.to_path_buf());
            }
        }
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let user_edge = std::path::PathBuf::from(local_app_data)
                .join(r"Microsoft\Edge\Application\msedge.exe");
            if user_edge.exists() {
                return Some(user_edge);
            }
        }
    }
    None
}

const MAX_HTTP_HEADER: usize = 64 * 1024;
const MAX_HTTP_BODY: usize = 4 * 1024 * 1024;
const MAX_WS_PAYLOAD: usize = 16 * 1024 * 1024;

/// A running Edge helper. Dropping it closes Edge (its whole process tree)
/// and deletes its throwaway profile.
pub struct ChildGuard {
    pub child: Option<std::process::Child>,
    pub port: u16,
    pub profile_dir: PathBuf,
    /// `Browser.close` was already sent over the page's own connection.
    pub graceful_closed: bool,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if !self.graceful_closed && self.port != 0 {
                close_browser_cdp(self.port);
            }
            // Give Edge a moment to close by itself (it flushes its profile),
            // then end whatever is left of it.
            let deadline = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(50));
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let pid = child.id();
                let _ = std::process::Command::new("taskkill")
                    .args(["/F", "/T", "/PID", &pid.to_string()])
                    .creation_flags(0x08000000)
                    .output();
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        for _ in 0..5 {
            if std::fs::remove_dir_all(&self.profile_dir).is_ok() || !self.profile_dir.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }
}

/// Deletes Edge helper profiles left in the temp folder by an earlier run
/// that ended before it could (once per run; ones still in use stay).
fn remove_stale_profiles() {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) else { return };
        for e in rd.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            let ours = ["vertika-browser-", "vertika-comix-"].iter().any(|p| name.starts_with(p));
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(3600));
            if ours && old && e.file_type().is_ok_and(|t| t.is_dir()) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    });
}

/// Starts Edge off-screen at `url` with a fresh profile (`prefix` names its
/// folder) and DevTools on a free local port.
///
/// Note: Edge is intentionally launched with an explicit port and without a
/// Windows Job Object — assigning a kill-on-close job object or passing
/// `--remote-debugging-port=0` broke Cloudflare Turnstile's `/@waf/verify`
/// completion on a site that uses it. `ChildGuard::drop` cleans up the process tree via
/// CDP `Browser.close` and `taskkill /F /T`.
pub fn launch(url: &str, prefix: &str, purpose: &str) -> Result<ChildGuard, NetError> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let edge_exe =
        find_edge().ok_or_else(|| NetError::Other(format!("Microsoft Edge not found on system for {purpose}")))?;
    remove_stale_profiles();
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| NetError::Other(format!("Failed to bind local port: {e}")))?;
    let port = listener.local_addr().map_err(|e| NetError::Other(e.to_string()))?.port();
    drop(listener);
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let profile_dir = std::env::temp_dir().join(format!("{prefix}-{millis}-{}-{seq}", std::process::id()));
    let _ = std::fs::create_dir_all(&profile_dir);
    crate::app::trace(format_args!("Launching Edge helper off-screen for {purpose} on port {port}..."));
    let child = match std::process::Command::new(&edge_exe)
        .arg(format!("--app={url}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-sync")
        .arg("--window-position=120,120")
        .arg("--window-size=440,550")
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&profile_dir);
            return Err(NetError::Other(format!("Failed to spawn Edge: {e}")));
        }
    };
    Ok(ChildGuard {
        child: Some(child),
        port,
        profile_dir,
        graceful_closed: false,
    })
}

pub fn close_browser_cdp(port: u16) {
    if let Some(v) = http_get_json(port, "/json/version")
        && let Some(ws_url) = v["webSocketDebuggerUrl"].as_str()
    {
        let ws_path = if let Some(idx) = ws_url.find("/devtools/") {
            &ws_url[idx..]
        } else {
            ws_url
        };
        if let Ok(stream) = std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(300),
        ) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
            if let Ok(mut ws) = WsConn::connect(stream, &format!("127.0.0.1:{port}"), ws_path) {
                let _ = ws.send_text(r#"{"id":99999,"method":"Browser.close"}"#);
            }
        }
    }
}

pub fn http_get_json(port: u16, path: &str) -> Option<Value> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(500),
    )
    .ok()?;
    stream.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let mut scan_from = 0usize;
    let header_end;
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        if buf.len() + n > MAX_HTTP_HEADER {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(rel) = buf[scan_from..].windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = scan_from + rel;
            break;
        }
        scan_from = buf.len().saturating_sub(3);
    }

    let header_str = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut content_len = None;
    for line in header_str.lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse::<usize>().ok();
        }
    }

    let body_start = header_end + 4;
    if let Some(needed) = content_len {
        if needed > MAX_HTTP_BODY {
            return None;
        }
        let end = body_start.checked_add(needed)?;
        while buf.len() < end {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        serde_json::from_slice(buf.get(body_start..end)?).ok()
    } else {
        while buf.len() - body_start < MAX_HTTP_BODY {
            let n = match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            buf.extend_from_slice(&chunk[..n]);
        }
        serde_json::from_slice(buf.get(body_start..)?).ok()
    }
}

/// Buffered CDP WebSocket connection: preserves trailing bytes that arrive in
/// the same TCP segment as the HTTP 101 handshake, caps payload sizes, and
/// prevents mid-frame timeouts from desynchronizing framing.
pub struct WsConn {
    stream: std::net::TcpStream,
    buf: Vec<u8>,
    pos: usize,
}

impl WsConn {
    pub fn connect(mut stream: std::net::TcpStream, host: &str, path: &str) -> std::io::Result<Self> {
        use std::io::{Read, Write};
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes())?;
        let mut resp = Vec::new();
        let mut chunk = [0u8; 1024];
        let mut scan_from = 0usize;
        let header_end;
        loop {
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                let s = String::from_utf8_lossy(&resp);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!("WS handshake closed (received: {s})"),
                ));
            }
            if resp.len() + n > MAX_HTTP_HEADER {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "WS handshake header too large"));
            }
            resp.extend_from_slice(&chunk[..n]);
            if let Some(rel) = resp[scan_from..].windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = scan_from + rel;
                break;
            }
            scan_from = resp.len().saturating_sub(3);
        }
        if !resp[..header_end].windows(4).any(|w| w == b"101 ") {
            let s = String::from_utf8_lossy(&resp[..header_end]);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("WebSocket handshake did not return 101: {s}"),
            ));
        }
        let leftover = resp.split_off(header_end + 4);
        Ok(Self { stream, buf: leftover, pos: 0 })
    }

    pub fn send_text(&mut self, text: &str) -> std::io::Result<()> {
        ws_send_text(&mut self.stream, text)
    }

    fn read_exact_buf(&mut self, out: &mut [u8]) -> std::io::Result<()> {
        use std::io::Read;
        let mut written = 0;
        while written < out.len() {
            if self.pos < self.buf.len() {
                let avail = (self.buf.len() - self.pos).min(out.len() - written);
                out[written..written + avail].copy_from_slice(&self.buf[self.pos..self.pos + avail]);
                self.pos += avail;
                written += avail;
                if self.pos == self.buf.len() {
                    self.buf.clear();
                    self.pos = 0;
                }
            } else {
                let n = self.stream.read(&mut out[written..])?;
                if n == 0 {
                    return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "WS EOF"));
                }
                written += n;
            }
        }
        Ok(())
    }

    pub fn recv_text(&mut self) -> std::io::Result<Option<String>> {
        use std::io::Write;
        let mut first = [0u8; 1];
        if let Err(e) = self.read_exact_buf(&mut first) {
            if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(None);
            }
            return Err(e);
        }
        // Once the first byte of a frame arrives, give the remainder a generous
        // timeout so large CDP payloads don't time out mid-frame and desync.
        let prev_timeout = self.stream.read_timeout().ok().flatten();
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(5)));
        let res = (|| -> std::io::Result<Option<String>> {
            let mut second = [0u8; 1];
            self.read_exact_buf(&mut second)?;
            let opcode = first[0] & 0x0f;
            let has_mask = (second[0] & 0x80) != 0;
            let len_code = second[0] & 0x7f;
            let payload_len: usize = if len_code == 126 {
                let mut b = [0u8; 2];
                self.read_exact_buf(&mut b)?;
                u16::from_be_bytes(b) as usize
            } else if len_code == 127 {
                let mut b = [0u8; 8];
                self.read_exact_buf(&mut b)?;
                let len64 = u64::from_be_bytes(b);
                usize::try_from(len64).map_err(|_| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "WS frame length overflow")
                })?
            } else {
                len_code as usize
            };
            if payload_len > MAX_WS_PAYLOAD {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("WS frame payload too large ({payload_len} bytes)"),
                ));
            }
            let mask = if has_mask {
                let mut m = [0u8; 4];
                self.read_exact_buf(&mut m)?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; payload_len];
            self.read_exact_buf(&mut payload)?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            match opcode {
                0x9 => {
                    let _ = self.stream.write_all(&[0x8A, 0x80, 0x00, 0x00, 0x00, 0x00]);
                    Ok(None)
                }
                0x8 => Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "WS closed by peer")),
                0x1 => Ok(String::from_utf8(payload).ok()),
                _ => Ok(None),
            }
        })();
        let _ = self.stream.set_read_timeout(prev_timeout);
        res
    }
}

pub fn ws_send_text(stream: &mut std::net::TcpStream, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let payload = text.as_bytes();
    let len = payload.len();
    let mask: [u8; 4] = [0x56, 0x45, 0x52, 0x54];
    let mut frame = Vec::with_capacity(14 + len);
    frame.push(0x81);
    if len <= 125 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i % 4]);
    }
    stream.write_all(&frame)
}

fn domain_matches(cookie_domain: &str, target_domain: &str) -> bool {
    let cd = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    let td = target_domain.trim_start_matches('.').to_ascii_lowercase();
    cd == td || cd.ends_with(&format!(".{td}"))
}

pub fn resolve_session(
    challenge_url: &str,
    target_domain: &str,
    required_cookies: &[&str],
    detect_waf_verify: bool,
) -> Result<BrowserSession, NetError> {
    let mut guard = super::edge::launch(challenge_url, "vertika-browser", "Cloudflare / WAF challenge")?;
    let port = guard.port;

    let mut pages_val = None;
    let start_wait = Instant::now();
    while start_wait.elapsed() < Duration::from_secs(12) {
        std::thread::sleep(Duration::from_millis(350));
        if let Some(val) = http_get_json(port, "/json")
            && val.as_array().is_some_and(|a| a.iter().any(|p| p["type"] == "page"))
        {
            pages_val = Some(val);
            break;
        }
    }

    let pages = pages_val.ok_or_else(|| {
        NetError::Other("Timed out waiting for Edge CDP endpoint".into())
    })?;

    let target_page = pages
        .as_array()
        .and_then(|a| {
            a.iter().find(|p| {
                p["type"] == "page"
                    && p["url"].as_str().is_some_and(|u| u.contains(target_domain))
            })
        })
        .or_else(|| {
            pages.as_array().and_then(|a| a.iter().find(|p| p["type"] == "page"))
        })
        .ok_or_else(|| NetError::Other("No valid target page in Edge".into()))?;

    let ws_url = target_page["webSocketDebuggerUrl"]
        .as_str()
        .ok_or_else(|| NetError::Other("No webSocketDebuggerUrl in page".into()))?;

    let ws_path = if let Some(idx) = ws_url.find("/devtools/") {
        &ws_url[idx..]
    } else {
        ws_url
    };

    let stream = std::net::TcpStream::connect(("127.0.0.1", port))
        .map_err(|e| NetError::Other(format!("Failed to connect to CDP WebSocket: {e}")))?;
    stream.set_read_timeout(Some(Duration::from_millis(200)))
        .map_err(|e| NetError::Other(e.to_string()))?;

    let mut ws = WsConn::connect(stream, &format!("127.0.0.1:{port}"), ws_path)
        .map_err(|e| NetError::Other(format!("WS handshake failed: {e}")))?;

    ws.send_text(r#"{"id":1,"method":"Network.enable"}"#)
        .map_err(|e| NetError::Other(format!("Failed to send Network.enable: {e}")))?;

    ws.send_text(r#"{"id":2,"method":"Browser.getVersion"}"#)
        .map_err(|e| NetError::Other(format!("Failed to send Browser.getVersion: {e}")))?;

    let mut user_agent = String::new();
    let solve_start = Instant::now();
    let mut last_poll: Option<Instant> = None;
    let mut resolved_session: Option<BrowserSession> = None;
    let mut msg_id = 100u64;

    while solve_start.elapsed() < Duration::from_secs(25) {
        if last_poll.is_none_or(|t| t.elapsed() >= Duration::from_millis(300)) {
            msg_id += 1;
            let get_cookies_cmd = format!(r#"{{"id":{msg_id},"method":"Storage.getCookies"}}"#);
            if ws.send_text(&get_cookies_cmd).is_err() {
                break;
            }
            last_poll = Some(Instant::now());
        }

        let text = match ws.recv_text() {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(_) => break,
        };
        if let Ok(val) = serde_json::from_str::<Value>(&text) {
            if val["id"] == 2
                && let Some(ua) = val["result"]["userAgent"].as_str()
            {
                user_agent = ua.to_owned();
            }
            if detect_waf_verify
                && val["method"] == "Network.responseReceived"
                && let Some(resp_url) = val["params"]["response"]["url"].as_str()
                && resp_url.contains("/@waf/verify")
            {
                crate::app::trace(format_args!("Edge received /@waf/verify response for {target_domain}!"));
            }
            if let Some(cookies) = val["result"]["cookies"].as_array() {
                let has_required = !required_cookies.is_empty()
                    && required_cookies.iter().all(|req| {
                        cookies.iter().any(|c| {
                            c["name"] == *req
                                && c["domain"].as_str().is_some_and(|d| domain_matches(d, target_domain))
                        })
                    });
                let has_domain_cookies = cookies.iter().any(|c| {
                    c["domain"].as_str().is_some_and(|d| domain_matches(d, target_domain))
                });

                // When specific cookies (e.g. cf_clearance) are required, wait up to
                // 12s for them instead of accepting an early __cf_bm at 2s.
                let fallback_wait = if required_cookies.is_empty() {
                    Duration::from_millis(2000)
                } else {
                    Duration::from_millis(12000)
                };
                let solved = has_required || (solve_start.elapsed() > fallback_wait && has_domain_cookies);
                if solved {
                    let mut parts = Vec::new();
                    for c in cookies {
                        let domain = c["domain"].as_str().unwrap_or("");
                        if domain_matches(domain, target_domain)
                            && let (Some(name), Some(value)) = (c["name"].as_str(), c["value"].as_str())
                        {
                            parts.push(format!("{name}={value}"));
                        }
                    }
                    let cookie_header = parts.join("; ");
                    if !cookie_header.is_empty() {
                        crate::app::trace(format_args!("Edge detected cookies for {target_domain} in {}ms!", solve_start.elapsed().as_millis()));
                        let ua = if !user_agent.is_empty() {
                            user_agent.clone()
                        } else {
                            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0".to_owned()
                        };
                        let now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        resolved_session = Some(BrowserSession {
                            cookie_header,
                            user_agent: ua,
                            created_at: now,
                        });
                        break;
                    }
                }
            }
        }
    }

    let _ = ws.send_text(r#"{"id":99998,"method":"Page.close"}"#);
    let _ = ws.send_text(r#"{"id":99999,"method":"Browser.close"}"#);
    guard.graceful_closed = true;
    drop(guard);

    resolved_session.ok_or_else(|| NetError::Blocked(target_domain.to_owned()))
}
