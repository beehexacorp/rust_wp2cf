// Step 6 — visual comparison old vs new. Usage:
//   wp2cf compare --out <workspace> --target <http://127.0.0.1:8800 | https://preview…> [--n 12] [--paths /a/,/b/] [--height 3000]
// Needs a browser: preferably Node + Playwright (scripts/shot.mjs scrolls the page, so lazy-loaded images load, and
// freezes animations); otherwise a Chrome/Chromium binary (WP2CF_CHROME, or on PATH, or a Playwright download) driven
// from the command line — that cannot scroll, so lazy-loaded content may differ: treat its numbers as a rough guide.
// Screenshots both sites at desktop (1366) and mobile (390), computes the % of differing pixels, writes
// migration/compare/<slug>-<vp>.png (old | new | diff side by side) and migration/compare/report.json.
// The agent then LOOKS at the worst images and fixes templates/CSS. PNG decoding/encoding: the `png` crate.
use crate::logmsg;
use crate::util::*;
use indexmap::IndexSet;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const SHOT_MJS: &str = include_str!("../skills/rust_wp2cf/scripts/shot.mjs");

/// PHP's mt_srand()/mt_rand(min, max) (MT19937), so the sampled pages are the same as in the PHP edition.
pub struct MtRand {
    s: [u32; 624],
    i: usize,
}
impl MtRand {
    pub fn new(seed: u32) -> MtRand {
        let mut s = [0u32; 624];
        s[0] = seed;
        for i in 1..624 {
            s[i] = 1812433253u32.wrapping_mul(s[i - 1] ^ (s[i - 1] >> 30)).wrapping_add(i as u32);
        }
        let mut m = MtRand { s, i: 624 };
        m.reload();
        m
    }
    fn reload(&mut self) {
        for k in 0..624 {
            let y = (self.s[k] & 0x8000_0000) | (self.s[(k + 1) % 624] & 0x7fff_ffff);
            let mut v = self.s[(k + 397) % 624] ^ (y >> 1);
            if y & 1 != 0 {
                v ^= 0x9908_b0df;
            }
            self.s[k] = v;
        }
        self.i = 0;
    }
    fn next_u32(&mut self) -> u32 {
        if self.i >= 624 {
            self.reload();
        }
        let mut y = self.s[self.i];
        self.i += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }
    pub fn range(&mut self, min: i64, max: i64) -> i64 {
        let umax = (max - min) as u32;
        let mut r = self.next_u32();
        if umax == u32::MAX {
            return min + r as i64;
        }
        let umax = umax + 1;
        if umax & (umax - 1) != 0 {
            let limit = u32::MAX - (u32::MAX % umax) - 1;
            while r > limit {
                r = self.next_u32();
            }
        }
        min + (r % umax) as i64
    }
}

struct Img {
    w: usize,
    h: usize,
    px: Vec<u8>, // RGB
}
fn load_png(f: &str) -> Option<Img> {
    let mut dec = png::Decoder::new(std::fs::File::open(f).ok()?);
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        _ => return None,
    };
    let mut px = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = &buf[y * info.line_size..];
        for x in 0..w {
            let p = &row[x * ch..];
            if ch >= 3 {
                px.extend_from_slice(&p[..3]);
            } else {
                px.extend_from_slice(&[p[0], p[0], p[0]]);
            }
        }
    }
    Some(Img { w, h, px })
}
fn save_png(f: &str, w: usize, h: usize, px: &[u8]) -> bool {
    let Ok(file) = std::fs::File::create(f) else { return false };
    let mut e = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().and_then(|mut wr| wr.write_image_data(px)).is_ok()
}
/// Last row that is not (almost) white — page content height inside the fixed-size screenshot.
fn content_height(im: &Img) -> usize {
    for y in (0..im.h).rev() {
        let mut x = 0;
        while x < im.w {
            let p = &im.px[(y * im.w + x) * 3..];
            if p[0] < 250 || p[1] < 250 || p[2] < 250 {
                return y + 1;
            }
            x += 3;
        }
    }
    1
}

fn which(bin: &str) -> Option<String> {
    if bin.contains('/') {
        return Path::new(bin).is_file().then(|| bin.to_string());
    }
    std::env::var("PATH").ok()?.split(':').map(|d| format!("{}/{}", d, bin)).find(|p| Path::new(p).is_file())
}
fn find_chrome() -> Option<String> {
    let env = std::env::var("WP2CF_CHROME").ok().filter(|s| !s.is_empty());
    for b in env.into_iter().chain(["chromium", "chromium-browser", "google-chrome", "google-chrome-stable", "chrome"].map(String::from)) {
        if let Some(p) = which(&b) {
            return Some(p);
        }
    }
    let base = format!("{}/.cache/ms-playwright", std::env::var("HOME").unwrap_or_default());
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&base).ok()?.flatten().map(|e| e.path()).filter(|p| p.file_name().map(|n| n.to_string_lossy().starts_with("chromium-")).unwrap_or(false)).collect();
    dirs.sort();
    for d in dirs {
        for e in std::fs::read_dir(&d).ok()?.flatten() {
            let p = e.path().join("chrome");
            if e.file_name().to_string_lossy().starts_with("chrome-linux") && p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}
/// scripts/shot.mjs of the skill if present, else the copy built into the binary (written to a temp folder).
pub fn shot_script() -> String {
    let mut cands = vec![];
    if let Ok(d) = std::env::var("WP2CF_SKILL_DIR") {
        cands.push(PathBuf::from(d).join("scripts/shot.mjs"));
    }
    if let Ok(exe) = std::env::current_exe().and_then(|e| e.canonicalize()) {
        for up in exe.ancestors().skip(1).take(4) {
            cands.push(up.join("skills/rust_wp2cf/scripts/shot.mjs"));
        }
    }
    if let Some(p) = cands.into_iter().find(|p| p.is_file()) {
        return p.to_string_lossy().into_owned();
    }
    let dir = std::env::temp_dir().join("wp2cf-rust");
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join("shot.mjs");
    let _ = std::fs::write(&p, SHOT_MJS);
    p.to_string_lossy().into_owned()
}

fn shot_cli(chrome: &str, url: &str, w: usize, h: usize, ua: Option<&str>, file: &str) -> bool {
    let wait = std::env::var("WP2CF_WAIT_MS").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "15000".into());
    let mut cmd = Command::new(chrome);
    cmd.args(["--headless=new", "--no-sandbox", "--disable-gpu", "--hide-scrollbars", "--force-device-scale-factor=1"])
        .arg(format!("--window-size={},{}", w, h))
        .arg(format!("--virtual-time-budget={}", wait))
        .arg("--run-all-compositor-stages-before-draw")
        .arg(format!("--screenshot={}", file));
    if let Some(u) = ua {
        cmd.arg(format!("--user-agent={}", u));
    }
    cmd.arg(url).stdout(Stdio::null()).stderr(Stdio::null());
    let _ = std::fs::remove_file(file);
    let Ok(mut child) = cmd.spawn() else { return false };
    let t = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t.elapsed() > Duration::from_secs(90) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break,
        }
    }
    std::fs::metadata(file).map(|m| m.len() > 0).unwrap_or(false)
}

pub fn run(a: &Args) -> i32 {
    let ws = workspace(&realpath_or(a.get("out").unwrap_or(".")));
    let Some(target) = a.get("target") else { fail("usage: compare --out <dir> --target <url>", 2) };
    let out_dir = format!("{}/migration/compare", ws.root);
    // No way to take screenshots: still write report.json (one "skipped" row with the reason), so the run's summary
    // says why there is no visual check instead of silently showing nothing
    let skip = |reason: &str, fix: &str| -> ! {
        rrmdir(&out_dir);
        write_json(&format!("{}/report.json", out_dir), &json!([{"skipped": true, "reason": reason, "fix": fix}]));
        fail(&format!("compare skipped: {}. {}", reason, fix), 2)
    };
    let chrome = find_chrome();
    let node = which("node");
    let no_pw = std::env::var("WP2CF_NO_PLAYWRIGHT").map(|v| !v.is_empty()).unwrap_or(false);
    let shot = shot_script();
    let mut use_pw = false;
    if let (Some(n), false) = (&node, no_pw) {
        let t = std::env::temp_dir().join(format!("wp2cf-probe-{}.json", std::process::id()));
        let _ = std::fs::write(&t, "[]");
        use_pw = Command::new(n).arg(&shot).arg(&t).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false);
        let _ = std::fs::remove_file(&t);
    }
    if !use_pw && chrome.is_none() {
        skip(
            if node.is_none() {
                "no browser: Node is not installed (Playwright) and no Chrome/Chromium binary was found"
            } else if no_pw {
                "no browser: WP2CF_NO_PLAYWRIGHT is set and no Chrome/Chromium binary was found"
            } else {
                "no browser: Playwright is not installed for Node and no Chrome/Chromium binary was found"
            },
            "Install Playwright (npm i -g playwright && npx playwright install chromium) or a Chrome/Chromium binary, or set WP2CF_CHROME=/path/to/chrome",
        );
    }
    if use_pw {
        logmsg!("screenshots via Playwright");
    } else {
        logmsg!("screenshots via Chrome CLI ({}): no scrolling, numbers are a rough guide", chrome.as_deref().unwrap_or(""));
    }

    let survey = read_json(&ws.survey).unwrap_or(json!({}));
    let index = read_json(&format!("{}/migration/index.json", ws.root)).and_then(|v| v.as_array().cloned()).unwrap_or_default();
    rrmdir(&out_dir);
    let _ = std::fs::create_dir_all(&out_dir);
    let hmax: usize = a.get("height").and_then(|h| h.parse().ok()).unwrap_or(3000);

    let paths: Vec<String> = if let Some(p) = a.get("paths") {
        p.split(',').map(String::from).collect()
    } else {
        let n: usize = a.get("n").and_then(|x| x.parse().ok()).unwrap_or(12);
        let mut by_kind: indexmap::IndexMap<String, String> = indexmap::IndexMap::new();
        for i in &index {
            by_kind.entry(vstr(i.get("kind"))).or_insert_with(|| vstr(i.get("permalink")));
        }
        let base = read_json(&format!("{}/site.json", ws.data)).and_then(|s| s.get("basePath").and_then(|b| b.as_str()).map(String::from)).unwrap_or_else(|| "/".into());
        let mut set: IndexSet<String> = std::iter::once(base).chain(by_kind.values().cloned()).collect();
        let mut rest: Vec<String> = index.iter().map(|i| vstr(i.get("permalink"))).filter(|p| !set.contains(p)).collect();
        let mut mt = MtRand::new(7);
        while set.len() < n && !rest.is_empty() {
            let k = mt.range(0, rest.len() as i64 - 1) as usize;
            set.insert(rest.remove(k));
        }
        set.into_iter().collect()
    };

    let viewports: [(&str, usize, Option<&str>); 2] = [
        ("desktop", 1366, None),
        ("mobile", 390, Some("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148 Safari/604.1")),
    ];
    let tmp = std::env::temp_dir().join(format!("wp2cf-compare-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let origin = vstr(survey.get("origin"));
    // query pages were exported under a static path (/blog/?paged=2 → /blog/page/2/): screenshot the old site at its
    // original URL (crawl.json queries: static path → old URL)
    let old_url_of = read_json(&format!("{}/migration/crawl.json", ws.root)).and_then(|c| c.get("queries").and_then(|q| q.as_object().cloned())).unwrap_or_default();
    struct Job {
        vp: &'static str,
        path: String,
        width: usize,
        ua: Option<&'static str>,
        url: String,
        out: String,
    }
    let mut jobs: Vec<Job> = vec![];
    for (vp, w, ua) in viewports {
        for p in &paths {
            let enc = enc_path(p);
            let old_enc = match old_url_of.get(p).map(|v| vstr(Some(v))) {
                None => enc.clone(),
                Some(old) => match old.split_once('?') {
                    Some((b, q)) => format!("{}?{}", enc_path(b), q),
                    None => enc_path(&old),
                },
            };
            let n = jobs.len();
            jobs.push(Job { vp, path: p.clone(), width: w, ua, url: format!("{}{}", origin.trim_end_matches('/'), old_enc), out: tmp.join(format!("{}-old.png", n)).to_string_lossy().into_owned() });
            let n = jobs.len();
            jobs.push(Job { vp, path: p.clone(), width: w, ua, url: format!("{}{}", target.trim_end_matches('/'), enc), out: tmp.join(format!("{}-new.png", n)).to_string_lossy().into_owned() });
        }
    }
    let mut done: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    if use_pw {
        let spec: Vec<Value> = jobs.iter().map(|j| json!({"url": j.url, "width": j.width, "height": 900, "ua": j.ua, "out": j.out})).collect();
        let jf = tmp.join("jobs.json");
        let _ = std::fs::write(&jf, json_compact(&Value::Array(spec)));
        let o = Command::new(node.as_ref().unwrap()).arg(&shot).arg(&jf).stderr(Stdio::null()).output();
        let text = o.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let text = text.trim();
        let start = if text.starts_with('[') { 0 } else { text.rfind("\n[").map(|i| i + 1).unwrap_or(0) };
        if let Ok(Value::Array(rs)) = serde_json::from_str::<Value>(&text[start..]) {
            for r in rs {
                done.insert(vstr(r.get("out")), truthy(r.get("ok")));
            }
        }
    } else {
        for j in &jobs {
            done.insert(j.out.clone(), shot_cli(chrome.as_ref().unwrap(), &j.url, j.width, hmax, j.ua, &j.out));
        }
    }

    let mut report: Vec<Value> = vec![];
    for k in (0..jobs.len()).step_by(2) {
        let (jo, jn) = (&jobs[k], &jobs[k + 1]);
        let ok_o = *done.get(&jo.out).unwrap_or(&false);
        let ok_n = *done.get(&jn.out).unwrap_or(&false);
        let mut r = json!({"path": jo.path, "viewport": jo.vp, "old": if ok_o { "ok" } else { "screenshot failed" }, "new": if ok_n { "ok" } else { "screenshot failed" }});
        let ia = if ok_o { load_png(&jo.out) } else { None };
        let ib = if ok_n { load_png(&jn.out) } else { None };
        if let (Some(ia), Some(ib)) = (ia, ib) {
            let w = jo.width;
            let (ha, hb) = if use_pw { (ia.h, ib.h) } else { (content_height(&ia), content_height(&ib)) };
            let hh = (if use_pw { 5000 } else { hmax }).min(ha.max(hb)).max(1);
            let canvas = |im: &Img| -> Vec<u8> {
                let mut c = vec![255u8; w * hh * 3];
                for y in 0..hh.min(im.h) {
                    let n = w.min(im.w) * 3;
                    c[y * w * 3..y * w * 3 + n].copy_from_slice(&im.px[y * im.w * 3..y * im.w * 3 + n]);
                }
                c
            };
            let (ca, cb) = (canvas(&ia), canvas(&ib));
            let ow = w * 3 + 20;
            let mut out = vec![136u8; ow * hh * 3];
            let mut bad = 0usize;
            for y in 0..hh {
                let row = y * ow * 3;
                out[row..row + w * 3].copy_from_slice(&ca[y * w * 3..(y + 1) * w * 3]);
                out[row + (w + 10) * 3..row + (2 * w + 10) * 3].copy_from_slice(&cb[y * w * 3..(y + 1) * w * 3]);
                for x in 0..w {
                    let i = (y * w + x) * 3;
                    let (p1, p2) = (&ca[i..i + 3], &cb[i..i + 3]);
                    let d: i32 = (0..3).map(|c| (p1[c] as i32 - p2[c] as i32).abs()).sum();
                    let o = row + (2 * w + 20 + x) * 3;
                    if d > 48 {
                        bad += 1;
                        out[o..o + 3].copy_from_slice(&[255, 0, 0]);
                    } else {
                        let g = (p1[0] as f64 + p1[1] as f64 + p1[2] as f64) / 3.0;
                        let v = (200.0 + g / 5.0) as u8;
                        out[o..o + 3].copy_from_slice(&[v, v, v]);
                    }
                }
            }
            let slug = if jo.path.trim_matches('/').is_empty() { "home".to_string() } else { slugify(&jo.path) };
            let file = format!("{}/{}-{}.png", out_dir, slug, jo.vp);
            save_png(&file, ow, hh, &out);
            r["diffPct"] = round2(100.0 * bad as f64 / (w * hh) as f64);
            r["heightOld"] = json!(ha);
            r["heightNew"] = json!(hb);
            r["image"] = json!(format!("migration/compare/{}", Path::new(&file).file_name().unwrap().to_string_lossy()));
        }
        logmsg!("compare {} {} → {}%", jo.vp, jo.path, r.get("diffPct").map(|d| d.to_string()).unwrap_or_else(|| vstr(r.get("new"))));
        report.push(r);
    }
    let _ = std::fs::remove_dir_all(&tmp);
    let key = |r: &Value| r.get("diffPct").and_then(|d| d.as_f64()).unwrap_or(999.0);
    report.sort_by(|x, y| key(y).partial_cmp(&key(x)).unwrap_or(std::cmp::Ordering::Equal));
    write_json(&format!("{}/report.json", out_dir), &Value::Array(report.clone()));
    let ok: Vec<f64> = report.iter().filter_map(|r| r.get("diffPct").and_then(|d| d.as_f64())).collect();
    println!(
        "{}",
        json_encode(
            &json!({"samples": report.len(), "avgDiffPct": if ok.is_empty() { Value::Null } else { round2(ok.iter().sum::<f64>() / ok.len() as f64) }, "worst": report.iter().take(6).collect::<Vec<_>>()}),
            &JsonOpts { pretty: true, unicode: false }
        )
    );
    0
}

#[cfg(test)]
mod tests {
    #[test]
    fn mt_rand_matches_php() {
        // php -r 'mt_srand(7); echo mt_rand(0,9), mt_rand(0,9), mt_rand(0,99), mt_rand(0,4), mt_rand(0,1000);' → 5 2 21 1 211
        let mut m = super::MtRand::new(7);
        let v: Vec<i64> = vec![m.range(0, 9), m.range(0, 9), m.range(0, 99), m.range(0, 4), m.range(0, 1000)];
        assert_eq!(v, vec![5, 2, 21, 1, 211]);
    }
}
