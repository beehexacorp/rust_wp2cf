// Downloads same-site static assets into public/ at the SAME path, so every old URL keeps working.
// CSS is parsed for url()/@import and fetched recursively; absolute site URLs inside CSS are relativized.
use crate::http::{http_many, Resp};
use crate::logmsg;
use crate::util::*;
use indexmap::IndexMap;
use regex::Regex;
use std::sync::OnceLock;

pub const MAX_FILE: usize = 25 * 1024 * 1024; // Workers static assets per-file limit

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}
fn asset_ext() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(?i)\.(jpe?g|png|gif|webp|avif|svg|ico|bmp|tiff?|css|js|mjs|json|map|woff2?|ttf|otf|eot|mp4|webm|ogg|mp3|wav|m4a|pdf|docx?|xlsx?|pptx?|zip|rar|7z|csv|txt|xml|gz)$")
}

pub struct Assets {
    pub seen: IndexMap<String, String>, // path => ok | pending | missing:404 | too-large | error
    pub queue: IndexMap<String, bool>,
    pub origin: String,
    pub hosts: Vec<String>,
    pub public_dir: String,
    pub concurrency: usize,
    pub base_path: String,
}

impl Assets {
    pub fn new(origin: &str, hosts: &[String], public_dir: &str, concurrency: usize, base_path: &str) -> Assets {
        Assets {
            seen: IndexMap::new(),
            queue: IndexMap::new(),
            origin: origin.to_string(),
            hosts: hosts.to_vec(),
            public_dir: public_dir.to_string(),
            concurrency,
            base_path: base_path.to_string(),
        }
    }

    pub fn is_asset(&self, p: Option<&str>) -> bool {
        let Some(p) = p else { return false };
        !p.is_empty()
            && asset_ext().is_match(p)
            && !p.starts_with("/wp-admin")
            && !p.starts_with("/wp-json")
            && (p.starts_with(&self.base_path) || p.starts_with("/wp-content/") || p.starts_with("/wp-includes/"))
    }

    fn add(&mut self, p: Option<String>) {
        if self.is_asset(p.as_deref()) {
            let p = p.unwrap();
            if !self.seen.contains_key(&p) {
                self.queue.insert(p, true);
            }
        }
    }

    /// Scan an HTML/CSS/JSON string for same-site asset URLs and queue them.
    pub fn collect(&mut self, s: &str, base: Option<&str>) {
        if s.is_empty() {
            return;
        }
        let base = base.unwrap_or(&self.origin).to_string();
        let s = s.replace("\\/", "/");
        static ABS: OnceLock<Regex> = OnceLock::new();
        // (?:https?:)?//[^\s"'()<>,]+ | (?<=["'(\s,=])/(?!/)[^\s"'()<>,]+   (look-around done with a capture)
        let abs = re(&ABS, r#"(?:https?:)?//[^ \t\n\x0B\x0C\r"'()<>,]+|["'( \t\n\x0B\x0C\r,=](/[^/ \t\n\x0B\x0C\r"'()<>,][^ \t\n\x0B\x0C\r"'()<>,]*)"#);
        let found: Vec<String> = abs
            .captures_iter(&s)
            .map(|c| c.get(1).map(|m| m.as_str()).unwrap_or_else(|| c.get(0).unwrap().as_str()).to_string())
            .collect();
        for u in found {
            let u = u.replace("&amp;", "&");
            let u = u.trim_end_matches(['.', ';']);
            let p = site_path(u, &base, &self.hosts);
            self.add(p);
        }
        // relative references (images/logo.png, ../uploads/x.jpg) in HTML attributes, resolved against base,
        // which should be the URL of the page the HTML comes from
        static REL: OnceLock<Regex> = OnceLock::new();
        let rel = re(&REL, r#"(?i)(?-u:\b)(?:src|href|data-src|data-lazy-src|poster)=["']([^"' \t\n\x0B\x0C\r]+)["']|(?-u:\b)srcset=["']([^"']+)["']"#);
        let mut cands: Vec<String> = vec![];
        for m in rel.captures_iter(&s) {
            if let Some(ss) = m.get(2).filter(|x| !x.as_str().is_empty()) {
                for x in ss.as_str().split(',') {
                    let t = php_trim(x);
                    cands.push(t.split(is_php_space).next().unwrap_or("").to_string());
                }
            } else if let Some(x) = m.get(1) {
                cands.push(x.as_str().to_string());
            }
        }
        for u in cands {
            let u = u.replace("&amp;", "&");
            let c0 = u.chars().next();
            if u.is_empty() || matches!(c0, Some('/' | '#' | '?' | '{')) || has_scheme(&u) {
                continue;
            }
            let p = site_path(&u, &base, &self.hosts);
            self.add(p);
        }
    }

    pub fn collect_css(&mut self, css: &str, base: &str) {
        static CSS: OnceLock<Regex> = OnceLock::new();
        // url\(\s*(['"]?)([^'")]+)\1\s*\)|@import\s+(['"])([^'"]+)\3   (back-references spelled out)
        let r = re(&CSS, r#"url\([ \t\n\x0B\x0C\r]*(?:'([^'")]+)'|"([^'")]+)"|([^'")]+))[ \t\n\x0B\x0C\r]*\)|@import[ \t\n\x0B\x0C\r]+(?:'([^'"]+)'|"([^'"]+)")"#);
        let found: Vec<String> = r
            .captures_iter(css)
            .map(|c| (1..=5).find_map(|i| c.get(i)).map(|m| php_trim(m.as_str()).to_string()).unwrap_or_default())
            .collect();
        for u in found {
            if u.is_empty() || u.starts_with("data:") {
                continue;
            }
            let p = site_path(&u, base, &self.hosts);
            self.add(p);
        }
    }

    pub fn flush(&mut self) {
        while !self.queue.is_empty() {
            let batch: Vec<String> = self.queue.keys().cloned().collect();
            self.queue.clear();
            let mut todo: Vec<(String, String)> = vec![];
            for p in batch {
                if self.seen.contains_key(&p) {
                    continue;
                }
                let dest = format!("{}{}", self.public_dir, p);
                let size = std::fs::metadata(&dest).ok().filter(|m| m.is_file()).map(|m| m.len()).unwrap_or(0);
                if size > 0 && !p.ends_with(".css") {
                    self.seen.insert(p, "ok".into());
                    continue;
                }
                self.seen.insert(p.clone(), "pending".into());
                let url = format!("{}{}", self.origin.trim_end_matches('/'), enc_path(&p));
                todo.push((p, url));
            }
            for chunk in todo.chunks(40) {
                let urls: Vec<String> = chunk.iter().map(|x| x.1.clone()).collect();
                let res = http_many(&urls, self.concurrency, 3);
                for ((p, url), r) in chunk.iter().zip(res) {
                    self.store(p, url, r);
                }
            }
        }
    }

    fn store(&mut self, p: &str, url: &str, r: Resp) {
        if !r.ok {
            let v = if r.status != 0 { format!("missing:{}", r.status) } else { "error".into() };
            if r.status == 0 {
                logmsg!("asset error {} {}", p, r.error);
            }
            self.seen.insert(p.to_string(), v);
            return;
        }
        if r.body.len() > MAX_FILE {
            self.seen.insert(p.to_string(), "too-large".into());
            logmsg!("too large (>25MB), left on origin: {}", p);
            return;
        }
        let dest = format!("{}{}", self.public_dir, p);
        let mut body = r.body;
        if p.ends_with(".css") {
            let css = String::from_utf8_lossy(&body).into_owned();
            self.collect_css(&css, url);
            body = relativize(&css, &self.hosts).into_bytes();
        }
        let dir = std::path::Path::new(&dest).parent().unwrap().to_path_buf();
        let ok = (dir.is_dir() || std::fs::create_dir_all(&dir).is_ok()) && std::fs::write(&dest, &body).is_ok();
        if !ok {
            self.seen.insert(p.to_string(), "error".into());
            logmsg!("asset not written {} (a file and a folder share this path, or the disk is full)", p);
            return;
        }
        self.seen.insert(p.to_string(), "ok".into());
    }

    pub fn summary(&self) -> serde_json::Value {
        let mut s: IndexMap<String, i64> = IndexMap::new();
        for v in self.seen.values() {
            *s.entry(v.split(':').next().unwrap().to_string()).or_insert(0) += 1;
        }
        serde_json::to_value(s).unwrap()
    }
    pub fn problems(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.seen
                .iter()
                .filter(|(_, v)| *v != "ok")
                .map(|(p, v)| serde_json::json!({"path": p, "status": v}))
                .collect(),
        )
    }
}

fn has_scheme(u: &str) -> bool {
    // ^[a-z][a-z0-9+.-]*:  (case-insensitive)
    let Some(i) = u.find(':') else { return false };
    let s = &u[..i];
    let mut ch = s.chars();
    matches!(ch.next(), Some(c) if c.is_ascii_alphabetic()) && ch.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}
