// Minimal static file server for dist/ (std only), used by `migrate` for the visual compare and by `wp2cf serve`.
// Like the PHP edition's `php -S`, it ignores _redirects; fine for comparing.
use crate::util::decoded_path;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};

fn mime(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("xml") => "application/xml",
        Some("txt") => "text/plain; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("eot") => "application/vnd.ms-fontobject",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn resolve(root: &Path, url_path: &str) -> Option<PathBuf> {
    let p = decoded_path(url_path.split(['?', '#']).next().unwrap_or("/"))?;
    let rel = p.trim_start_matches('/');
    let f = root.join(rel);
    if f.is_file() {
        return Some(f);
    }
    let idx = f.join("index.html");
    if idx.is_file() {
        return Some(idx);
    }
    let html = root.join(format!("{}.html", rel.trim_end_matches('/')));
    html.is_file().then_some(html)
}

fn handle(root: &Path, mut s: TcpStream) {
    let mut line = String::new();
    {
        let mut r = BufReader::new(&s);
        if r.read_line(&mut line).is_err() {
            return;
        }
        let mut h = String::new();
        while r.read_line(&mut h).map(|n| n > 2).unwrap_or(false) {
            h.clear();
        }
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    let (code, file) = match resolve(root, path) {
        Some(f) => (200, Some(f)),
        None => (404, Some(root.join("404.html")).filter(|f| f.is_file())),
    };
    let body = file.as_ref().and_then(|f| std::fs::read(f).ok()).unwrap_or_else(|| b"Not found".to_vec());
    let ct = file.as_ref().map(|f| mime(f)).unwrap_or("text/plain");
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        code,
        if code == 200 { "OK" } else { "Not Found" },
        ct,
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    if method != "HEAD" {
        let _ = s.write_all(&body);
    }
}

/// Serve `dir` on 127.0.0.1:port (0 = any free port) in background threads. Returns the port.
pub fn start(dir: &str, port: u16) -> std::io::Result<u16> {
    let root = PathBuf::from(dir);
    let l = TcpListener::bind(("127.0.0.1", port))?;
    let port = l.local_addr()?.port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let root = root.clone();
            std::thread::spawn(move || handle(&root, s));
        }
    });
    Ok(port)
}
