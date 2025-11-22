//! Local web page that shows the viral gallery and can fetch more posts.
//!
//! Binds to 127.0.0.1 only. Requests whose Host or Origin is not this server
//! are rejected, so other websites cannot read the gallery or start downloads.

use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::viral::{self, Period, ViralOpts};

const PAGE: &str = include_str!("gallery.html");

#[derive(Default, Serialize)]
struct Status {
    running: bool,
    log: Vec<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct FetchRequest {
    source: String,
    #[serde(default = "default_period")]
    period: Period,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_period() -> Period {
    Period::Week
}
fn default_limit() -> usize {
    8
}

struct App {
    out_dir: PathBuf,
    gallery: PathBuf,
    port: u16,
    defaults: ViralOpts,
    status: Mutex<Status>,
}

type Resp = Response<Box<dyn Read + Send>>;

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

fn text(code: u16, body: impl Into<String>, ctype: &str) -> Resp {
    let body = body.into().into_bytes();
    let len = body.len();
    Response::new(
        StatusCode(code),
        vec![
            header("Content-Type", ctype),
            header("X-Content-Type-Options", "nosniff"),
        ],
        Box::new(Cursor::new(body)) as Box<dyn Read + Send>,
        Some(len),
        None,
    )
}

fn json<T: Serialize>(v: &T) -> Resp {
    text(
        200,
        serde_json::to_string(v).unwrap_or_else(|_| "null".into()),
        "application/json",
    )
}

fn get_header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

impl App {
    fn allowed_hosts(&self) -> [String; 2] {
        [
            format!("127.0.0.1:{}", self.port),
            format!("localhost:{}", self.port),
        ]
    }

    /// Blocks DNS rebinding (Host) and cross-site requests (Origin).
    fn same_origin(&self, req: &Request) -> bool {
        let hosts = self.allowed_hosts();
        let host_ok = get_header(req, "Host").is_some_and(|h| hosts.iter().any(|a| a == h));
        let origin_ok = get_header(req, "Origin")
            .is_none_or(|o| hosts.iter().any(|a| o == format!("http://{a}")));
        host_ok && origin_ok
    }

    fn handle(self: &Arc<Self>, req: &mut Request) -> Resp {
        if !self.same_origin(req) {
            return text(403, "forbidden", "text/plain");
        }
        let path = req.url().split('?').next().unwrap_or("/").to_string();
        match (req.method(), path.as_str()) {
            (Method::Get, "/") => text(200, PAGE, "text/html; charset=utf-8"),
            (Method::Get, "/api/posts") => json(&viral::load_manifest(&self.gallery)),
            (Method::Get, "/api/status") => json(&*self.status.lock().unwrap()),
            (Method::Post, "/api/fetch") => self.start_fetch(req),
            (Method::Get, p) if p.starts_with("/media/") => {
                let range = get_header(req, "Range").map(String::from);
                self.media(&p["/media/".len()..], range.as_deref())
            }
            _ => text(404, "not found", "text/plain"),
        }
    }

    fn start_fetch(self: &Arc<Self>, req: &mut Request) -> Resp {
        // Requiring JSON forces a CORS preflight for cross-site callers.
        let is_json =
            get_header(req, "Content-Type").is_some_and(|c| c.starts_with("application/json"));
        if !is_json {
            return text(415, "expected application/json", "text/plain");
        }
        let mut body = String::new();
        if req
            .as_reader()
            .take(16 * 1024)
            .read_to_string(&mut body)
            .is_err()
        {
            return text(400, "bad body", "text/plain");
        }
        let fr: FetchRequest = match serde_json::from_str(&body) {
            Ok(f) => f,
            Err(e) => return text(400, format!("bad request: {e}"), "text/plain"),
        };
        let sources = viral::split_sources(&fr.source);
        if sources.is_empty() {
            return text(400, "enter a search, a profile or some links", "text/plain");
        }
        if sources.len() > 50 {
            return text(400, "too many links (50 at most)", "text/plain");
        }
        for s in &sources {
            if let Err(e) = viral::resolve_source(s, fr.period) {
                return text(400, format!("{e:#}"), "text/plain");
            }
        }

        {
            let mut st = self.status.lock().unwrap();
            if st.running {
                return text(409, "a fetch is already running", "text/plain");
            }
            *st = Status {
                running: true,
                ..Default::default()
            };
        }

        let opts = ViralOpts {
            sources,
            period: fr.period,
            limit: fr.limit.clamp(1, 50),
            ..self.defaults.clone()
        };
        let app = Arc::clone(self);
        thread::spawn(move || {
            let log = |line: &str| {
                println!("{line}");
                let mut st = app.status.lock().unwrap();
                st.log.push(line.to_string());
                let excess = st.log.len().saturating_sub(200);
                st.log.drain(..excess);
            };
            let result = viral::run(&opts, &app.out_dir, &log);
            let mut st = app.status.lock().unwrap();
            st.running = false;
            if let Err(e) = result {
                eprintln!("✗ {e:#}");
                st.error = Some(format!("{e:#}"));
            }
        });
        json(&serde_json::json!({ "started": true }))
    }

    fn media(&self, rel: &str, range: Option<&str>) -> Resp {
        let rel = percent_decode(rel);
        let Some(path) = resolve(&self.gallery, &rel) else {
            return text(404, "not found", "text/plain");
        };
        let Ok(mut file) = File::open(&path) else {
            return text(404, "not found", "text/plain");
        };
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        let ctype = content_type(&path);

        let (code, start, len) = match range.and_then(|r| parse_range(r, size)) {
            Some((s, e)) => (206, s, e - s + 1),
            None if range.is_some() && size > 0 => {
                return Response::new(
                    StatusCode(416),
                    vec![header("Content-Range", &format!("bytes */{size}"))],
                    Box::new(std::io::empty()) as Box<dyn Read + Send>,
                    Some(0),
                    None,
                );
            }
            None => (200, 0, size),
        };
        if file.seek(SeekFrom::Start(start)).is_err() {
            return text(500, "seek failed", "text/plain");
        }
        let mut headers = vec![
            header("Content-Type", ctype),
            header("Accept-Ranges", "bytes"),
            header("Cache-Control", "max-age=3600"),
        ];
        if code == 206 {
            headers.push(header(
                "Content-Range",
                &format!("bytes {start}-{}/{size}", start + len - 1),
            ));
        }
        Response::new(
            StatusCode(code),
            headers,
            Box::new(file.take(len)) as Box<dyn Read + Send>,
            Some(len as usize),
            None,
        )
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(hex) = std::str::from_utf8(&b[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Resolve a request path inside `root`, refusing anything that escapes it.
fn resolve(root: &Path, rel: &str) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    let p = root.join(rel).canonicalize().ok()?;
    (p.starts_with(&root) && p.is_file()).then_some(p)
}

/// Parse a single `bytes=a-b` range into an inclusive (start, end).
fn parse_range(h: &str, size: u64) -> Option<(u64, u64)> {
    let spec = h.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || size == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        (size.saturating_sub(n), size - 1)
    } else {
        let s: u64 = a.parse().ok()?;
        let e = if b.is_empty() {
            size - 1
        } else {
            b.parse::<u64>().ok()?.min(size - 1)
        };
        (s, e)
    };
    (start <= end && start < size).then_some((start, end))
}

fn content_type(p: &Path) -> &'static str {
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "opus" | "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

pub fn serve(out_dir: PathBuf, port: u16, open: bool, defaults: ViralOpts) -> Result<()> {
    let server =
        Server::http(("127.0.0.1", port)).map_err(|e| anyhow!("binding port {port}: {e}"))?;
    let port = server.server_addr().to_ip().map_or(port, |a| a.port());
    let gallery = viral::gallery_dir(&out_dir);
    std::fs::create_dir_all(&gallery)?;
    let app = Arc::new(App {
        out_dir,
        gallery,
        port,
        defaults,
        status: Mutex::default(),
    });

    let url = format!("http://127.0.0.1:{port}/");
    println!("Gallery: {url}  (Ctrl+C to stop)");
    if open {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = std::process::Command::new(opener).arg(&url).spawn();
    }

    for mut req in server.incoming_requests() {
        let app = Arc::clone(&app);
        thread::spawn(move || {
            let resp = app.handle(&mut req);
            let _ = req.respond(resp);
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=0-5000", 1000), Some((0, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
    }

    #[test]
    fn resolve_stays_inside_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("viral");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/v.mp4"), b"x").unwrap();
        fs::write(dir.path().join("secret.txt"), b"x").unwrap();
        assert!(resolve(&root, "a/v.mp4").is_some());
        assert!(resolve(&root, "../secret.txt").is_none());
        assert!(resolve(&root, &percent_decode("a%2F..%2F..%2Fsecret.txt")).is_none());
        assert!(resolve(&root, "/etc/passwd").is_none());
        assert!(resolve(&root, "a").is_none());
    }

    #[test]
    fn decodes_percent() {
        assert_eq!(percent_decode("a%20b%5B1%5D.mp4"), "a b[1].mp4");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }
}
