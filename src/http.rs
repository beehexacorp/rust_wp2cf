// HTTP: one blocking agent (ureq, rustls, gzip/brotli, IPv4 first), a thread pool for concurrent fetches,
// retries on 429/5xx/network errors — the same behaviour as the PHP edition's curl_multi helpers.
use crate::util::UA;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct Resp {
    pub ok: bool,
    pub status: u16,
    pub url: String,
    pub body: Vec<u8>,
    pub headers: HashMap<String, String>,
    pub error: String,
}
impl Resp {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        ureq::AgentBuilder::new()
            .redirects(8)
            .timeout(Duration::from_secs(120))
            .timeout_connect(Duration::from_secs(20))
            .user_agent(UA)
            .try_proxy_from_env(true) // http_proxy / https_proxy / ALL_PROXY, like curl
            .resolver(|netloc: &str| -> std::io::Result<Vec<SocketAddr>> {
                let all: Vec<SocketAddr> = netloc.to_socket_addrs()?.collect();
                let v4: Vec<SocketAddr> = all.iter().filter(|a| a.is_ipv4()).cloned().collect();
                Ok(if v4.is_empty() { all } else { v4 })
            })
            .build()
    })
}

fn fetch(url: &str, accept: Option<&str>) -> Resp {
    let mut req = agent().get(url);
    if let Some(a) = accept {
        req = req.set("Accept", a);
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return Resp { url: url.to_string(), error: e.to_string(), ..Default::default() },
    };
    let status = resp.status();
    let final_url = resp.get_url().to_string();
    let mut headers = HashMap::new();
    for n in resp.headers_names() {
        if let Some(v) = resp.header(&n) {
            headers.insert(n.to_lowercase(), v.trim().to_string());
        }
    }
    let mut body = vec![];
    let mut status = status;
    let mut error = String::new();
    if let Err(e) = resp.into_reader().read_to_end(&mut body) {
        // transfer error (even if headers said 200): never keep a partial body
        status = 0;
        error = e.to_string();
        body.clear();
    }
    // a 200 with an empty body (some origins do this under concurrent load) is a failed fetch, not an empty file
    if (200..300).contains(&status) && status != 204 && body.is_empty() && headers.get("content-length").map(|s| s.as_str()) != Some("0") {
        status = 0;
        error = "empty body".into();
    }
    Resp { ok: (200..300).contains(&status), status, url: final_url, body, headers, error }
}

/// One URL with retries (429, 5xx, network errors).
pub fn http_get(url: &str, tries: u32, accept: Option<&str>) -> Resp {
    let mut last = Resp { url: url.to_string(), ..Default::default() };
    for i in 0..tries {
        let r = fetch(url, accept);
        if r.status == 429 || r.status >= 500 || r.status == 0 {
            let mut wait = 1_500_000u64 * ((i as u64 + 1).pow(2));
            if r.status == 0 {
                wait /= 2;
            }
            last = r;
            if i + 1 < tries {
                std::thread::sleep(Duration::from_micros(wait));
            }
            continue;
        }
        return r;
    }
    last
}

/// Fetch many URLs concurrently. Returns responses in input order.
pub fn http_multi(urls: &[String], limit: usize, accept: Option<&str>) -> Vec<Resp> {
    let limit = limit.max(1).min(urls.len().max(1));
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<Resp>>> = Mutex::new(vec![None; urls.len()]);
    std::thread::scope(|s| {
        for _ in 0..limit {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= urls.len() {
                    break;
                }
                let r = fetch(&urls[i], accept);
                out.lock().unwrap()[i] = Some(r);
            });
        }
    });
    out.into_inner().unwrap().into_iter().map(|r| r.unwrap_or_default()).collect()
}

/// Retrying concurrent fetch: failed (429/5xx/network) URLs are retried up to `tries` times.
pub fn http_many(urls: &[String], limit: usize, tries: u32) -> Vec<Resp> {
    let mut res = http_multi(urls, limit, None);
    for t in 1..tries {
        let retry: Vec<usize> = (0..res.len()).filter(|&i| res[i].status == 0 || res[i].status == 429 || res[i].status >= 500).collect();
        if retry.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_secs(t as u64 * 2));
        let again = http_multi(&retry.iter().map(|&i| urls[i].clone()).collect::<Vec<_>>(), (limit / 2).max(1), None);
        for (k, r) in retry.into_iter().zip(again) {
            res[k] = r;
        }
    }
    res
}

/// GET JSON; some hosts prepend garbage (BOM, PHP notices). Err(status) on failure (0 = bad JSON / network).
pub fn http_json(url: &str) -> Result<(Value, HashMap<String, String>), u16> {
    let r = http_get(url, 4, Some("application/json"));
    if !r.ok {
        return Err(r.status);
    }
    let t = r.text();
    let start = t.find(|c| c == '[' || c == '{').unwrap_or(0);
    match serde_json::from_str::<Value>(&t[start..]) {
        Ok(v) => Ok((v, r.headers)),
        Err(_) => Err(0),
    }
}
