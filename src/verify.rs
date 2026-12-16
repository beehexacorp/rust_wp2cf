// Step 5 — verify the build (dist/) against the old site. Usage: wp2cf verify --out <workspace> [--strict-links]
// Checks: every crawled URL + every old-sitemap URL is served (file or redirect), internal links/assets resolve,
// Workers static-asset limits. Writes migration/verify.json; exit 1 if any old URL would 404.
// --strict-links: broken internal links/assets also fail (deploy uses it for production).
use crate::export::Crawl;
use crate::util::*;
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

fn norm_path(p: &str) -> String {
    let mut segs: Vec<&str> = vec![];
    for s in p.split('/') {
        if s == ".." {
            segs.pop();
        } else if s != "." {
            segs.push(s);
        }
    }
    segs.join("/")
}

pub fn run(a: &Args) -> i32 {
    let ws = workspace(&realpath_or(a.get("out").unwrap_or(".")));
    let dist = format!("{}/dist", ws.root);
    if !std::path::Path::new(&dist).is_dir() {
        fail("no dist/ — run build first", 2);
    }
    let survey = read_json(&ws.survey).unwrap_or(json!({}));
    let crawl = read_json(&format!("{}/migration/crawl.json", ws.root)).map(|v| Crawl::from_json(&v)).unwrap_or_default();
    let assets_json = read_json(&format!("{}/migration/assets.json", ws.root)).unwrap_or(json!({"problems": []}));
    let files: BTreeMap<String, u64> = list_files(&dist);

    let mut redirects: Vec<(String, String)> = vec![];
    if let Ok(s) = std::fs::read_to_string(format!("{}/_redirects", dist)) {
        for l in s.split('\n') {
            let parts: Vec<&str> = php_trim(l).split(is_php_space).filter(|x| !x.is_empty()).collect();
            if parts.len() >= 2 && !parts[0].starts_with('#') {
                redirects.push((rawurldecode_str(parts[0]), parts[1].to_string()));
            }
        }
    }
    let redirected = |p: &str| -> bool {
        redirects.iter().any(|(f, _)| f == p || *f == p.trim_end_matches('/') || (f.ends_with('*') && p.starts_with(&f[..f.len() - 1])))
    };
    let served = |p: &str| -> Option<&'static str> {
        let clean = norm_path(p.split(['?', '#']).next().unwrap_or(""));
        if files.contains_key(&clean) {
            return Some("file");
        }
        let ns = clean.trim_end_matches('/');
        if files.contains_key(&format!("{}/index.html", ns)) || files.contains_key(&format!("{}.html", ns)) || (clean == "/" && files.contains_key("/index.html")) {
            return Some("page");
        }
        if redirected(&clean) {
            return Some("redirect");
        }
        None
    };

    let mut missing_old: Vec<String> = vec![];
    let base_path = read_json(&format!("{}/site.json", ws.data)).and_then(|s| s.get("basePath").and_then(|b| b.as_str()).map(String::from)).unwrap_or_else(|| "/".into());
    let hosts: Vec<String> = survey.get("hosts").and_then(|h| h.as_array()).map(|x| x.iter().map(|h| vstr(Some(h))).collect()).unwrap_or_default();
    let origin = survey.get("origin").map(|o| vstr(Some(o))).filter(|o| !o.is_empty()).unwrap_or_else(|| "https://example.invalid".into());
    // pages that were already gone on the old site (listed in its sitemap, but 404/410 when crawled)
    let gone_on_old: IndexSet<String> = crawl.failures.iter().filter(|(_, s)| s.as_i64() == Some(404) || s.as_i64() == Some(410)).map(|(p, _)| p.clone()).collect();
    let old_paths: Vec<String> = if let Some((targets, _)) = &crawl.sample {
        // sample runs only promise their 3 target pages
        targets.iter().filter(|p| crawl.pages.contains_key(*p)).cloned().collect()
    } else {
        let sm: Vec<String> = survey.get("sitemapPaths").and_then(|x| x.as_array()).map(|x| x.iter().map(|p| vstr(Some(p))).collect()).unwrap_or_default();
        let all: IndexSet<String> = crawl
            .pages
            .keys()
            .filter(|p| !crawl.queries.contains_key(*p))
            .cloned()
            .chain(sm.into_iter().filter(|p| !gone_on_old.contains(p)))
            .filter(|p| p.starts_with(&base_path))
            .collect();
        all.into_iter().collect()
    };
    let mut old_set: IndexSet<String> = old_paths.iter().cloned().collect();
    for p in &old_paths {
        if served(p).is_none() {
            missing_old.push(p.clone());
        }
    }

    // old query URLs (/blogs/?query-9-page=2, /?p=12): a static host serves the base page for them, so they are covered
    // only if the base page carries the alias script and the target exists
    let html_of = |p: &str| -> String {
        let n = p.trim_end_matches('/');
        for f in [Some(format!("{}/index.html", n)), Some(format!("{}.html", n)), if p == "/" { Some("/index.html".to_string()) } else { None }].into_iter().flatten() {
            if files.contains_key(&f) {
                return std::fs::read_to_string(format!("{}{}", dist, f)).unwrap_or_default();
            }
        }
        String::new()
    };
    let alias_re = Regex::new(r#"<script id="wp2cf-query-alias">[\s\S]*?\}\)\((\{[\s\S]*?\})\)</script>"#).unwrap();
    let alias_cache: RefCell<HashMap<String, serde_json::Map<String, Value>>> = RefCell::new(HashMap::new());
    let aliases = |b: &str| -> serde_json::Map<String, Value> {
        if let Some(v) = alias_cache.borrow().get(b) {
            return v.clone();
        }
        let o = alias_re
            .captures(&html_of(b))
            .and_then(|m| serde_json::from_str::<Value>(&m[1]).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        alias_cache.borrow_mut().insert(b.to_string(), o.clone());
        o
    };
    let old_queries: Vec<String> = if crawl.sample.is_some() {
        vec![]
    } else {
        crawl.queries.values().cloned().chain(crawl.redirects.iter().map(|r| r.0.clone()).filter(|f| f.contains('?'))).collect::<IndexSet<_>>().into_iter().collect()
    };
    for from in old_queries {
        old_set.insert(from.clone());
        let (b, key) = from.split_once('?').map(|(b, k)| (b.to_string(), k.to_string())).unwrap_or((from.clone(), String::new()));
        let t = aliases(&b).get(&key).map(|v| vstr(Some(v)));
        if t.map(|t| served(&t).is_none()).unwrap_or(true) {
            missing_old.push(from);
        }
    }

    // internal links / assets in built HTML
    let mut broken: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut query_links: IndexMap<String, Vec<String>> = IndexMap::new();
    let qlink_re = Regex::new(r#"<a\s[^>]*?href=["']([^"']*\?[^"']*)["']"#).unwrap();
    let ref_re = Regex::new(r#"(?:href|src|data-src|poster)=["'](/[^"'#?\s]*)|srcset=["']([^"']+)["']|url\(['"]?(/[^'")?#]+)"#).unwrap();
    let idx_re = Regex::new(r"index\.html$").unwrap();
    for f in files.keys() {
        if !f.ends_with(".html") {
            continue;
        }
        let html = std::fs::read(format!("{}{}", dist, f)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let page_url = format!("{}{}", origin.trim_end_matches('/'), idx_re.replace(f, ""));
        for m in qlink_re.captures_iter(&html) {
            let Some(q) = query_path(&m[1].replace("&amp;", "&"), &page_url, &hosts) else { continue };
            if let Some(al) = aliases(&q.base).get(&q.key).map(|v| vstr(Some(v))) {
                if served(&al).is_some() {
                    continue;
                }
            }
            let e = query_links.entry(q.from.clone()).or_default();
            if e.len() < 3 {
                e.push(f.clone());
            }
        }
        for m in ref_re.captures_iter(&html) {
            let targets: Vec<String> = if let Some(ss) = m.get(2).filter(|x| !x.as_str().is_empty()) {
                ss.as_str()
                    .split(',')
                    .map(|s| php_trim(s).split(is_php_space).next().unwrap_or("").to_string())
                    .filter(|s| s.starts_with('/') && !s.starts_with("//"))
                    .collect()
            } else {
                // (?!/) after the leading slash in the PHP pattern
                let t = m.get(1).or(m.get(3)).map(|x| x.as_str().to_string()).unwrap_or_default();
                if t.starts_with("//") {
                    continue;
                }
                vec![t]
            };
            for t in targets {
                let t = rawurldecode_str(&t.replace("&amp;", "&"));
                if t.is_empty() || served(&t).is_some() {
                    continue;
                }
                let e = broken.entry(t).or_default();
                if e.len() < 3 {
                    e.push(f.clone());
                }
            }
        }
    }
    // CSS url() references
    let css_re = Regex::new(r#"url\(\s*['"]?([^'")]+)['"]?\s*\)"#).unwrap();
    let ext_re = Regex::new(r"^(https?:)?//").unwrap();
    for f in files.keys() {
        if !f.ends_with(".css") {
            continue;
        }
        let css = std::fs::read(format!("{}{}", dist, f)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        for m in css_re.captures_iter(&css) {
            let u = php_trim(&m[1]).to_string();
            if u.starts_with("data:") || ext_re.is_match(&u) || u.starts_with('#') {
                continue;
            }
            let dir = match f.rfind('/') { Some(0) => "/".to_string(), Some(i) => f[..i].to_string(), None => ".".into() };
            let joined = if u.starts_with('/') { u.clone() } else { format!("{}/{}", if dir == "/" { "" } else { &dir }, u) };
            let t = norm_path(&joined).split(['?', '#']).next().unwrap_or("").to_string();
            if served(&t).is_none() {
                let e = broken.entry(t).or_default();
                if e.len() < 3 {
                    e.push(f.clone());
                }
            }
        }
    }
    let asset_ext = Regex::new(r"(?i)\.(jpe?g|png|gif|webp|avif|svg|ico|css|js|mjs|woff2?|ttf|otf|eot|mp4|webm|pdf)$").unwrap();
    let empty: Vec<String> = files.iter().filter(|(f, s)| **s == 0 && asset_ext.is_match(f)).map(|(f, _)| f.clone()).collect(); // a 0-byte image/CSS/JS is a failed download
    let big: Vec<String> = files.iter().filter(|(_, s)| **s > 25 * 1024 * 1024).map(|(f, _)| f.clone()).collect();
    let forms_pages = read_json(&format!("{}/migration/index.json", ws.root))
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|i| truthy(i.get("forms")))
        .count();
    let missing_old: Vec<String> = missing_old.into_iter().collect::<IndexSet<_>>().into_iter().collect();
    let n_old = old_set.len();
    let left: Vec<Value> = assets_json
        .get("problems")
        .and_then(|p| p.as_array())
        .map(|a| a.iter().filter(|p| vstr(p.get("status")) == "too-large").map(|p| p.get("path").cloned().unwrap_or(Value::Null)).collect())
        .unwrap_or_default();
    let sample = |m: &IndexMap<String, Vec<String>>, n: usize| -> Vec<Value> { m.iter().take(n).map(|(t, p)| json!({"target": t, "on": p})).collect() };
    let truncated = crawl.truncated;
    let file_limit_ok = files.len() <= 20000;
    let result = json!({
        "oldUrls": n_old, "oldUrlsServed": n_old - missing_old.len(),
        "coverage": if n_old > 0 { round2(100.0 * (n_old - missing_old.len()) as f64 / n_old as f64) } else { json!(0) },
        "missingOld": missing_old.iter().take(200).collect::<Vec<_>>(), "goneOnOld": gone_on_old.iter().take(100).collect::<Vec<_>>(),
        "crawlTruncated": truncated,
        "brokenInternal": broken.len(), "queryLinks": query_links.len(),
        "queryLinksSample": sample(&query_links, 50),
        "brokenSample": sample(&broken, 100),
        "emptyFiles": empty.iter().take(100).collect::<Vec<_>>(), "distFiles": files.len(), "fileLimitOk": file_limit_ok, "filesOver25MB": big,
        "assetsLeftOnOrigin": left,
        "pagesWithForms": forms_pages, "redirects": redirects.len(),
    });
    write_json(&format!("{}/migration/verify.json", ws.root), &result);
    let mut shown = result.clone();
    shown["missingOld"] = json!(missing_old.iter().take(20).collect::<Vec<_>>());
    shown["brokenSample"] = json!(sample(&broken, 20));
    println!("{}", json_encode(&shown, &JsonOpts { pretty: true, unicode: false }));
    let bad = !missing_old.is_empty() || !query_links.is_empty() || (a.flag("strict-links") && !broken.is_empty()) || !empty.is_empty() || truncated > 0 || !big.is_empty() || !file_limit_ok;
    if bad { 1 } else { 0 }
}
