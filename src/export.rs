// Step 2 — export. Usage: wp2cf export --out <workspace> [--sample] [--max-pages 5000] [--concurrency 6] [--no-crawl]
// --sample: only 3 pages (homepage, one content page, one listing page) — a quick demo of the migrated site.
// REST metadata + crawl of every public URL. Each URL becomes content/pages/<path>.html = frontmatter (metadata,
// SEO head, shell + fragment ids) + the page's main content HTML. Theme chrome (header/sidebar/footer) is
// deduplicated into content/_data/shells.json, CSS/JS into fragments.json. Same-site assets go to public/.
use crate::assets::Assets;
use crate::dom;
use crate::http::{http_json, http_many};
use crate::logmsg;
use crate::survey::rest_url;
use crate::util::*;
use indexmap::{IndexMap, IndexSet};
use kuchikiki::NodeRef;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

const DROP_SCRIPT: &str = r"(?i)wp-emoji|emoji-release|comment-reply|contact-form-7|wpcf7|recaptcha|grecaptcha|hcaptcha|turnstile|admin-bar|stats\.wp\.com|akismet|wpforms|gravityforms|gform|ninja-forms|fluentform|wp-api-fetch|wp\.apiFetch\.nonce|wpApiSettings|speculationrules|jetpack-stats|_stq(?-u:\b)";
const NAV_STATE: &str = r"(?-u:\b)(current-menu-item|current_page_item|current-menu-ancestor|current-menu-parent|current_page_parent|current_page_ancestor|current-cat|current-post-ancestor)(?-u:\b)";
const SEO_SEL: &str = r#"head title, head meta[name=description], head meta[name=robots], head meta[name^="twitter:"], head meta[property^="og:"], head meta[property^="article:"], head link[rel=canonical], head link[rel=alternate][hreflang], head link[rel=prev], head link[rel=next], script[type="application/ld+json"]"#;
const HEAD_KEEP: &str = r#"link[rel=stylesheet], link[rel=preload], link[rel=preconnect], link[rel=dns-prefetch], link[rel=icon], link[rel="shortcut icon"], link[rel=apple-touch-icon], link[rel=modulepreload], style, script, noscript, meta[name=viewport], meta[name=theme-color], meta[name="google-site-verification"], meta[name="facebook-domain-verification"]"#;
const STRIP_SEL: &str = r#"#wpadminbar, link[rel=EditURI], link[rel=wlwmanifest], link[rel=pingback], link[rel=shortlink], link[rel="https://api.w.org/"], link[rel=profile], meta[name=generator], link[type="application/json+oembed"], link[type="text/xml+oembed"], link[rel=alternate][type="application/rss+xml"], link[rel=alternate][type="application/atom+xml"]"#;
const TEMPLATE_CLASS: &str = r"^(home|blog|archive|category|tag|author|date|search|single|page|attachment|error404|single-[a-z-]+|page-template[A-Za-z0-9_-]*|post-type-archive[A-Za-z0-9_-]*|[A-Za-z0-9_-]*sidebar[A-Za-z0-9_-]*|elementor-template[A-Za-z0-9_-]*|elementor-page|wp-custom-logo|wp-embed-responsive)$";
const SKIP: &str = r"^/(wp-admin|wp-login\.php|wp-json|xmlrpc\.php|wp-cron\.php|wp-signup\.php|wp-activate\.php|cgi-bin)|/(feed|trackback)/?$|/amp/?$";

fn rx(cell: &'static OnceLock<Regex>, p: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(p).unwrap())
}
macro_rules! re {
    ($p:expr) => {{
        static R: OnceLock<Regex> = OnceLock::new();
        rx(&R, $p)
    }};
}

#[derive(Default)]
pub struct Crawl {
    pub pages: IndexMap<String, String>,
    pub queries: IndexMap<String, String>, // static path => old URL
    pub aliases: IndexMap<String, String>, // old query URL => base page
    pub redirects: Vec<(String, String, i64)>,
    pub failures: Vec<(String, Value)>,
    pub sample: Option<(Vec<String>, Vec<String>)>, // targets, references
    pub truncated: i64,
}
impl Crawl {
    pub fn to_json(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("pages".into(), json!(self.pages));
        m.insert("queries".into(), json!(self.queries));
        m.insert("aliases".into(), json!(self.aliases));
        m.insert("redirects".into(), Value::Array(self.redirects.iter().map(|r| json!([r.0, r.1, r.2])).collect()));
        m.insert("failures".into(), Value::Array(self.failures.iter().map(|f| json!([f.0, f.1])).collect()));
        if let Some((t, r)) = &self.sample {
            m.insert("sample".into(), json!({"targets": t, "references": r}));
        }
        m.insert("truncated".into(), json!(self.truncated));
        Value::Object(m)
    }
    pub fn from_json(v: &Value) -> Crawl {
        let map = |k: &str| -> IndexMap<String, String> {
            v.get(k).and_then(|x| x.as_object()).map(|o| o.iter().map(|(a, b)| (a.clone(), vstr(Some(b)))).collect()).unwrap_or_default()
        };
        let strs = |x: Option<&Value>| -> Vec<String> { x.and_then(|a| a.as_array()).map(|a| a.iter().map(|s| vstr(Some(s))).collect()).unwrap_or_default() };
        Crawl {
            pages: map("pages"),
            queries: map("queries"),
            aliases: map("aliases"),
            redirects: v.get("redirects").and_then(|x| x.as_array()).map(|a| a.iter().map(|r| (vstr(r.get(0)), vstr(r.get(1)), r.get(2).and_then(|x| x.as_i64()).unwrap_or(301))).collect()).unwrap_or_default(),
            failures: v.get("failures").and_then(|x| x.as_array()).map(|a| a.iter().map(|r| (vstr(r.get(0)), r.get(1).cloned().unwrap_or(Value::Null))).collect()).unwrap_or_default(),
            sample: v.get("sample").filter(|s| s.is_object()).map(|s| (strs(s.get("targets")), strs(s.get("references")))),
            truncated: v.get("truncated").and_then(|x| x.as_i64()).unwrap_or(0),
        }
    }
}

struct Prepared {
    doc: NodeRef,
    seo: String,
    title: String,
    head: Vec<String>,
    foot: Vec<String>,
    forms: Vec<String>,
    page_title: String,
    body_class: String,
    lang: Option<String>,
}

type Step = (String, usize);

struct Ex<'a> {
    ws: &'a Workspace,
    origin: String,
    hosts: Vec<String>,
    meta: &'a IndexMap<String, Value>,
    crawl: &'a Crawl,
    query_old: IndexMap<String, String>,
    query_target: IndexMap<String, String>,
    noscripts: HashMap<String, String>,
    fragments: IndexMap<String, String>,
    assets: Assets,
}

impl<'a> Ex<'a> {
    fn hide_noscript(&mut self, html: &str) -> String {
        let r = re!(r"(?is)(<script(?-u:\b).*?</script>)|(<noscript(?-u:\b)[^>]*>.*?</noscript>)");
        let mut out = String::with_capacity(html.len());
        let mut last = 0;
        for c in r.captures_iter(html) {
            let m = c.get(0).unwrap();
            out.push_str(&html[last..m.start()]);
            if c.get(1).is_some() {
                out.push_str(m.as_str());
            } else {
                let id = hash36(m.as_str());
                self.noscripts.insert(id.clone(), m.as_str().to_string());
                out.push_str(&format!("<template data-wp2cf-ns=\"{}\"></template>", id));
            }
            last = m.end();
        }
        out.push_str(&html[last..]);
        out
    }
    fn restore_noscript(&self, html: &str) -> String {
        let mut html = html.to_string();
        // Dom\HTMLDocument (PHP) writes the SVG attribute xml:space back as plain `space`; put the prefix back
        if html.contains(" space=\"") {
            html = re!(r#"(?i)(<(?:svg|text|tspan|style|script|pre)(?-u:\b)[^>]*?)[ \t\n\x0B\x0C\r]space="(preserve|default)""#)
                .replace_all(&html, "$1 xml:space=\"$2\"")
                .into_owned();
        }
        if !html.contains("data-wp2cf-ns=") {
            return html;
        }
        re!(r#"<template data-wp2cf-ns="([a-z0-9]+)"></template>"#)
            .replace_all(&html, |c: &regex::Captures| self.noscripts.get(&c[1]).cloned().unwrap_or_default())
            .into_owned()
    }
    fn read_raw(&mut self, p: &str) -> String {
        let f = format!("{}/{}", self.ws.raw, self.crawl.pages[p]);
        let s = std::fs::read(&f).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        self.hide_noscript(&s)
    }
    fn frag(&mut self, html: &str) -> Option<String> {
        let h = php_trim(&relativize(&self.restore_noscript(html), &self.hosts)).to_string();
        if h.is_empty() {
            return None;
        }
        let id = hash36(&h);
        self.fragments.entry(id.clone()).or_insert_with(|| h.clone());
        self.assets.collect(&h, None);
        Some(id)
    }
    fn resolve_query(&self, from: &str) -> Option<String> {
        let mut t = self.query_target.get(from).cloned();
        if let Some(x) = t.clone() {
            if x.contains('?') {
                t = self.query_target.get(&x).cloned();
            }
        }
        t.filter(|t| !t.contains('?'))
    }
    fn url_of_page(&self, p: &str) -> String {
        let old = self.query_old.get(p).map(|s| s.as_str()).unwrap_or(p);
        format!("{}{}", self.origin, enc_path(old.split('?').next().unwrap()))
    }
    fn keep(&mut self, el: &NodeRef) -> Option<String> {
        if dom::local_name(el) == "script" {
            let src = dom::attr(el, "src").unwrap_or_default();
            let probe = if !src.is_empty() {
                src
            } else {
                format!("{} {}", dom::attr(el, "id").unwrap_or_default(), substr_bytes(&el.text_contents(), 300))
            };
            if re!(DROP_SCRIPT).is_match(&probe) {
                return None;
            }
        }
        self.frag(&dom::outer_html(el))
    }

    /// Parse + clean one page; pull SEO tags and CSS/JS out of the DOM. Deterministic (same input → same DOM).
    fn prepare(&mut self, p: &str) -> Prepared {
        let raw = self.read_raw(p);
        let doc = dom::parse(&raw);
        for n in dom::qsa(&doc, STRIP_SEL) {
            dom::remove(&n);
        }
        let mut forms = vec![];
        for f in dom::qsa(&doc, "form") {
            let kind = if dom::matches(&f, ".search-form, [role=search]") || !dom::qsa(&f, "input[name=s]").is_empty() {
                "search"
            } else if dom::matches(&f, ".comment-form, #commentform") {
                "comment"
            } else {
                "form"
            };
            if kind == "comment" {
                dom::remove(&dom::closest(&f, "#respond, .comment-respond").unwrap_or(f.clone()));
                continue;
            }
            if kind != "search" {
                for h in dom::qsa(&f, "input[type=hidden]") {
                    dom::remove(&h);
                }
            }
            let label = [dom::attr(&f, "id"), dom::attr(&f, "class"), dom::attr(&f, "action")]
                .into_iter()
                .flatten()
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            forms.push(format!("{}:{}", kind, substr_bytes(&label, 60)));
            dom::set_attr(&f, "data-wp2cf-form", kind);
        }
        // links like ?query-9-page=2 would serve the base page on a static host → point them at the exported page
        let page_url = self.url_of_page(p);
        for el in dom::qsa(&doc, r#"a[href*="?"]"#) {
            let href = dom::attr(&el, "href").unwrap_or_default();
            let q = query_path(&href.replace("&amp;", "&"), &page_url, &self.hosts);
            if let Some(t) = q.and_then(|q| self.resolve_query(&q.from)) {
                let frag = resolve_url(&href, &page_url).and_then(|r| r.fragment).map(|f| format!("#{}", f)).unwrap_or_default();
                dom::set_attr(&el, "href", &format!("{}{}", t, frag));
            }
        }
        for n in dom::qsa(&doc, "[data-nonce], [data-wp-nonce]") {
            dom::remove_attr(&n, "data-nonce");
            dom::remove_attr(&n, "data-wp-nonce");
        }
        let seo_nodes = dom::qsa(&doc, SEO_SEL);
        let seo = seo_nodes.iter().map(dom::outer_html).collect::<Vec<_>>().join("\n");
        let title = dom::qs(&doc, "head title").map(|t| php_trim(&t.text_contents()).to_string()).unwrap_or_default();
        for n in seo_nodes {
            dom::remove(&n);
        }
        let mut head = vec![];
        if let Some(h) = dom::head(&doc) {
            for c in dom::child_elements(&h) {
                if dom::matches(&c, HEAD_KEEP) {
                    if let Some(id) = self.keep(&c) {
                        head.push(id);
                    }
                }
            }
        }
        // scripts/styles in <body> become foot fragments (order kept); removed from the DOM so shells stay clean
        let mut foot = vec![];
        for el in dom::qsa(&doc, "body script, body style, body link[rel=stylesheet]") {
            if dom::matches(&el, r#"script[type="application/ld+json"]"#) {
                continue;
            }
            if let Some(id) = self.keep(&el) {
                foot.push(id);
            }
            dom::remove(&el);
        }
        let m = self.meta.get(p);
        let mut page_title = m.map(|m| dom::text_of(&vstr(m.get("title").and_then(|t| t.get("rendered"))))).unwrap_or_default();
        if page_title.is_empty() {
            page_title = dom::qs(&doc, "h1").map(|h| php_trim(&h.text_contents()).to_string()).unwrap_or_default();
        }
        let body_class = dom::body(&doc).and_then(|b| dom::attr(&b, "class")).unwrap_or_default();
        let body_class = php_trim(&collapse_ascii_ws(&body_class)).to_string();
        let lang = dom::document_element(&doc).and_then(|e| dom::attr(&e, "lang")).filter(|l| !l.is_empty());
        Prepared { doc, seo, title, head, foot, forms, page_title, body_class, lang }
    }

    /// Remove page-specific noise so the same theme chrome hashes the same on every page.
    fn normalize(&self, html: &str, title: &str) -> String {
        let mut out = relativize(html, &self.hosts);
        out = re!(NAV_STATE).replace_all(&out, "").into_owned();
        out = re!(r#"[ \t\n\x0B\x0C\r]+aria-current="page""#).replace_all(&out, "").into_owned();
        out = re!(r#"class="([^"]*)""#)
            .replace_all(&out, |c: &regex::Captures| format!("class=\"{}\"", php_trim(&collapse_ascii_ws(&c[1]))))
            .into_owned();
        out = re!(r"(?-u:\b)(postid|page-id|post|term|category-id|tag-id|author-id)-[0-9]+(?-u:\b)").replace_all(&out, "$1-0").into_owned();
        if !title.is_empty() && title.chars().count() > 3 {
            let e = esc_html(title);
            let q = |s: &str| s.replace('\'', "&#8217;").replace('–', "&#8211;");
            let vs: IndexSet<String> = [title.to_string(), e.clone(), e.replace('"', "&quot;"), q(title), q(&e)].into_iter().collect();
            for v in vs {
                out = out.replace(&format!(">{}<", v), "><!--WP2CF-TITLE--><");
            }
        }
        out
    }

    fn diff_paths(&self, at: &str, a: &NodeRef, bt: &str, b: &NodeRef, pth: &[Step], out: &mut Vec<Vec<Step>>) {
        let html = |e: &NodeRef| if dom::local_name(e) == "body" { dom::inner_html(e) } else { dom::outer_html(e) };
        if self.normalize(&html(a), at) == self.normalize(&html(b), bt) {
            return;
        }
        let top = pth.is_empty(); // <body>: its class is stored per page, so don't let it count as a difference
        if !top && (own_text(a) != own_text(b) || self.normalize(&attrs_json(a), at) != self.normalize(&attrs_json(b), bt)) {
            out.push(pth.to_vec());
            return;
        }
        let ca = dom::child_elements(a);
        let cb = dom::child_elements(b);
        let pairs = align_kids(&ca, &cb);
        if pairs.is_empty() {
            out.push(pth.to_vec());
            return;
        }
        if !top && (pairs.len() as f64) < (ca.len().max(cb.len()) as f64) / 2.0 {
            out.push(pth.to_vec());
            return;
        }
        for (i, j) in pairs {
            let mut np = pth.to_vec();
            np.push(step(&ca[i]));
            self.diff_paths(at, &ca[i], bt, &cb[j], &np, out);
        }
    }
}

fn own_text(e: &NodeRef) -> String {
    let mut t = String::new();
    for n in e.children() {
        if let Some(x) = n.as_text() {
            t.push_str(&x.borrow());
        }
    }
    php_trim(&collapse_ascii_ws(&t)).to_string()
}
fn attrs_json(e: &NodeRef) -> String {
    let mut m = serde_json::Map::new();
    for (k, v) in dom::attrs(e) {
        m.insert(k, Value::String(v));
    }
    json_compact(&Value::Object(m))
}
/// Element signature used to align children across pages: tag#id.firstClass (numbers normalized).
fn sig(e: &NodeRef) -> String {
    let cls = dom::attr(e, "class").unwrap_or_default();
    let first = php_trim(&cls).split(is_php_space).next().unwrap_or("").to_string();
    let d = re!(r"[0-9]+");
    format!("{}#{}.{}", dom::local_name(e), d.replace_all(&dom::attr(e, "id").unwrap_or_default(), "0"), d.replace_all(&first, "0"))
}
/// Path step = [signature, nth child with that signature] — robust to extra/missing siblings.
fn step(e: &NodeRef) -> Step {
    let s = sig(e);
    let mut n = 0;
    if let Some(p) = dom::parent_element(e) {
        for c in dom::child_elements(&p) {
            if dom::same(&c, e) {
                break;
            }
            if sig(&c) == s {
                n += 1;
            }
        }
    }
    (s, n)
}
/// LCS alignment of two child lists by signature → matched index pairs.
fn align_kids(ca: &[NodeRef], cb: &[NodeRef]) -> Vec<(usize, usize)> {
    let a: Vec<String> = ca.iter().map(sig).collect();
    let b: Vec<String> = cb.iter().map(sig).collect();
    let (na, nb) = (a.len(), b.len());
    let mut l = vec![vec![0u32; nb + 1]; na + 1];
    for i in (0..na).rev() {
        for j in (0..nb).rev() {
            l[i][j] = if a[i] == b[j] { l[i + 1][j + 1] + 1 } else { l[i + 1][j].max(l[i][j + 1]) };
        }
    }
    let mut pairs = vec![];
    let (mut i, mut j) = (0, 0);
    while i < na && j < nb {
        if a[i] == b[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if l[i + 1][j] >= l[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}
fn lca(paths: &[Vec<Step>]) -> Vec<Step> {
    let mut acc = paths[0].clone();
    for p in &paths[1..] {
        let mut i = 0;
        while i < acc.len() && i < p.len() && acc[i] == p[i] {
            i += 1;
        }
        acc.truncate(i);
    }
    acc
}
fn main_fallback(d: &NodeRef) -> Option<NodeRef> {
    for sel in ["main", "[role=main]", "#main", "#primary", ".site-main", "#content", ".content-area"] {
        if let Some(el) = dom::qs(d, sel) {
            if dom::closest(&el, "header, footer, nav").is_none() {
                return Some(el);
            }
        }
    }
    dom::body(d)
}
fn node_at(d: &NodeRef, pth: &[Step]) -> Option<NodeRef> {
    let mut cur = dom::body(d)?;
    for (s, n) in pth {
        let m: Vec<NodeRef> = dom::child_elements(&cur).into_iter().filter(|x| sig(x) == *s).collect();
        cur = m.get(*n)?.clone();
    }
    Some(cur)
}
fn template_key(cls: &str) -> String {
    let r = re!(TEMPLATE_CLASS);
    let mut c: Vec<&str> = cls.split(' ').filter(|x| r.is_match(x)).collect();
    c.sort();
    c.join(" ")
}
fn kind_of(cls: &str) -> &'static str {
    let h = |w: &str| Regex::new(&format!(r"(?-u:\b){}(?-u:\b)", regex::escape(w))).unwrap().is_match(cls);
    if h("single-post") {
        "post"
    } else if h("page") && !h("archive") && !h("blog") {
        "page"
    } else if h("category") {
        "category"
    } else if h("tag") {
        "tag"
    } else if h("author") {
        "author"
    } else if h("date") {
        "date"
    } else if h("home") || h("blog") {
        "home"
    } else if h("archive") {
        "archive"
    } else if h("single") {
        "single"
    } else {
        "other"
    }
}

pub fn run(a: &Args) -> i32 {
    let Some(out) = a.get("out") else { fail("usage: export --out <dir>", 2) };
    let ws = workspace(&realpath_or(out));
    let survey = read_json(&ws.survey).unwrap_or_else(|| fail("run survey first", 1));
    if survey.get("isWordPress") == Some(&Value::Bool(false)) {
        fail(&format!("not a WordPress site (see {}) — wp2cf only migrates WordPress", ws.survey), 3);
    }
    let max: i64 = a.get("max-pages").map(|v| v.parse().unwrap_or(0)).unwrap_or(5000);
    let conc: i64 = a.get("concurrency").map(|v| v.parse().unwrap_or(0)).unwrap_or(6);
    if max < 1 || conc < 1 {
        fail("--max-pages and --concurrency must be at least 1", 2);
    }
    let sample = a.flag("sample");
    let origin = vstr(survey.get("origin"));
    let hosts: Vec<String> = survey["hosts"].as_array().map(|x| x.iter().map(|h| vstr(Some(h))).collect()).unwrap_or_default();
    let input = vstr(survey.get("input"));
    let mut input_url = if input.starts_with("http") { input.clone() } else { format!("https://{}", input) };
    // example.com/blog redirecting to /blog/: the crawl root is /blog/, not / (only this case; a homepage that
    // redirects elsewhere, e.g. / → /en/, keeps the root of the URL as typed)
    let path_of = |u: &str| parse_url(u).and_then(|x| x.path).unwrap_or_default();
    let typed = { let p = path_of(&input_url); if p.is_empty() { "/".to_string() } else { p } };
    let home_url = vstr(survey.get("homeUrl"));
    if !typed.ends_with('/') && path_of(&home_url) == format!("{}/", typed) {
        input_url = home_url.clone();
    }
    let ip = { let p = path_of(&input_url); if p.is_empty() { "/".to_string() } else { p } };
    let base_path = match ip.rfind('/') { Some(i) => ip[..=i].to_string(), None => "/".to_string() };
    let base_path = if base_path.is_empty() { "/".to_string() } else { base_path };
    let mut assets = Assets::new(&origin, &hosts, &ws.public, 8, &base_path);
    let rest = survey.get("rest").and_then(|r| r.as_str()).filter(|r| !r.is_empty()).map(String::from);
    let rest_s = rest.as_deref();

    // ---------- 1. REST metadata ----------
    let rest_all = |route: &str, fields: &str| -> Vec<Value> {
        let mut out = vec![];
        for page in 1..1000 {
            let q = format!("per_page=100&page={}{}", page, if fields.is_empty() { String::new() } else { format!("&_fields={}", fields) });
            match http_json(&rest_url(rest_s, &origin, route, &q).unwrap()) {
                Ok((d, h)) => {
                    let arr = d.as_array().cloned().unwrap_or_default();
                    let empty = arr.is_empty();
                    out.extend(arr);
                    let pages: i64 = h.get("x-wp-totalpages").and_then(|x| x.trim().parse().ok()).unwrap_or(1);
                    if page >= pages || empty {
                        break;
                    }
                }
                Err(code) => {
                    if code != 400 && page == 1 {
                        logmsg!("REST {}: {}", route, if code == 0 { "bad JSON".to_string() } else { format!("HTTP {}", code) });
                    }
                    break;
                }
            }
        }
        out
    };
    let rest_one = |route: &str, q: &str| -> Vec<Value> {
        match http_json(&rest_url(rest_s, &origin, route, q).unwrap()) {
            Ok((Value::Array(d), _)) => d,
            _ => vec![],
        }
    };
    let mut meta: IndexMap<String, Value> = IndexMap::new();
    let mut terms: IndexMap<&str, Vec<Value>> = IndexMap::new();
    terms.insert("categories", vec![]);
    terms.insert("tags", vec![]);
    terms.insert("authors", vec![]);
    let mut media_by_id: IndexMap<String, (String, String)> = IndexMap::new();
    let item_fields = "id,type,date,date_gmt,modified,modified_gmt,slug,status,link,title,excerpt,author,featured_media,categories,tags,parent,menu_order,template,comment_status";
    let add_meta = |meta: &mut IndexMap<String, Value>, items: Vec<Value>, rb: &str| {
        for mut it in items {
            let link = vstr(it.get("link"));
            if link.is_empty() {
                continue;
            }
            if let Some(p) = site_path(&link, &origin, &hosts) {
                if let Some(o) = it.as_object_mut() {
                    o.entry("rest_base").or_insert(json!(rb));
                }
                meta.insert(p, it);
            }
        }
    };
    let add_media = |mb: &mut IndexMap<String, (String, String)>, assets: &mut Assets, list: Vec<Value>| {
        for m in list {
            let src = vstr(m.get("source_url"));
            let sp = site_path(&src, &origin, &hosts).unwrap_or(src);
            mb.insert(vstr(m.get("id")), (sp, vstr(m.get("alt_text"))));
            assets.collect(&json_compact(&m), Some(&origin));
        }
    };
    if rest.is_some() && !sample {
        for t in survey["types"].as_array().cloned().unwrap_or_default() {
            let rb = vstr(t.get("rest_base"));
            let n = survey["counts"].get(&rb).and_then(|n| n.as_i64());
            if !n.map(|n| n > 0).unwrap_or(false) {
                continue;
            }
            let items = rest_all(&format!("/wp/v2/{}", rb), item_fields);
            logmsg!("REST {}: {}", rb, items.len());
            add_meta(&mut meta, items, &rb);
        }
        terms["categories"] = rest_all("/wp/v2/categories", "id,name,slug,description,parent,count,link");
        terms["tags"] = rest_all("/wp/v2/tags", "id,name,slug,description,count,link");
        terms["authors"] = rest_all("/wp/v2/users", "id,name,slug,description,link");
        let media = rest_all("/wp/v2/media", "id,source_url,alt_text,media_details"); // every generated size, so srcset/lightbox links keep working
        add_media(&mut media_by_id, &mut assets, media);
        logmsg!("{} categories, {} tags, {} authors, {} media", terms["categories"].len(), terms["tags"].len(), terms["authors"].len(), media_by_id.len());
    } else if rest.is_some() {
        add_meta(&mut meta, rest_one("/wp/v2/posts", &format!("per_page=2&_fields={}", item_fields)), "posts");
        if meta.is_empty() {
            let pages: Vec<Value> = rest_one("/wp/v2/pages", &format!("per_page=5&_fields={}", item_fields))
                .into_iter()
                .filter(|x| site_path(&vstr(x.get("link")), &origin, &hosts).as_deref() != Some(base_path.as_str()))
                .take(2)
                .collect();
            add_meta(&mut meta, pages, "pages");
        }
        terms["categories"] = rest_one("/wp/v2/categories", "per_page=100&orderby=count&order=desc&_fields=id,name,slug,description,parent,count,link")
            .into_iter()
            .filter(|c| c.get("count").and_then(|n| n.as_i64()).unwrap_or(0) > 0)
            .collect();
        let ids = |k: &str| -> String {
            let mut v: IndexSet<String> = IndexSet::new();
            for m in meta.values() {
                match m.get(k) {
                    Some(Value::Array(a)) => a.iter().filter(|x| truthy(Some(x))).for_each(|x| { v.insert(vstr(Some(x))); }),
                    Some(x) if truthy(Some(x)) => { v.insert(vstr(Some(x))); }
                    _ => {}
                }
            }
            v.into_iter().collect::<Vec<_>>().join(",")
        };
        let (t, au, fm) = (ids("tags"), ids("author"), ids("featured_media"));
        if !t.is_empty() {
            terms["tags"] = rest_one("/wp/v2/tags", &format!("include={}&_fields=id,name,slug,description,count,link", t));
        }
        if !au.is_empty() {
            terms["authors"] = rest_one("/wp/v2/users", &format!("include={}&_fields=id,name,slug,description,link", au));
        }
        if !fm.is_empty() {
            let media = rest_one("/wp/v2/media", &format!("include={}&_fields=id,source_url,alt_text,media_details", fm));
            add_media(&mut media_by_id, &mut assets, media);
        }
    }

    // ---------- 2. Crawl (raw HTML kept in migration/raw → rerun later steps with --no-crawl) ----------
    let crawl_file = format!("{}/migration/crawl.json", ws.root);
    let mut crawl = if a.flag("no-crawl") { read_json(&crawl_file).map(|v| Crawl::from_json(&v)) } else { None };
    if crawl.is_none() {
        let skip = re!(SKIP);
        let mut c = Crawl::default();
        let mut queue: Vec<String> = vec![];
        let mut seen: IndexSet<String> = IndexSet::new();
        let mut queries: IndexMap<String, String> = IndexMap::new();
        let mut truncated = 0i64;
        let enqueue = |p: Option<String>, queue: &mut Vec<String>, seen: &mut IndexSet<String>, truncated: &mut i64, assets: &Assets| {
            let Some(p) = p else { return };
            if p.is_empty() || seen.contains(&p) {
                return;
            }
            if !p.starts_with(&base_path) || skip.is_match(&p) || assets.is_asset(Some(&p)) {
                return;
            }
            if seen.len() as i64 >= max {
                *truncated += 1;
                return;
            }
            seen.insert(p.clone());
            queue.push(p);
        };
        macro_rules! enq {
            ($p:expr) => {
                enqueue($p, &mut queue, &mut seen, &mut truncated, &assets)
            };
        }
        // query-string URLs that select content (?query-9-page=2, ?paged=2, ?page_id=5 …): crawled at their original
        // URL, stored under a static path (queries: static path => old URL)
        macro_rules! enq_query {
            ($q:expr) => {
                if let Some(q) = $q {
                    if !seen.contains(&q.to) && q.base.starts_with(&base_path) && !skip.is_match(&q.base) {
                        queries.insert(q.to.clone(), q.from.clone());
                        enq!(Some(q.to.clone()));
                    }
                }
            };
        }
        let sitemap_paths: Vec<String> = survey["sitemapPaths"].as_array().map(|x| x.iter().map(|p| vstr(Some(p))).collect()).unwrap_or_default();
        if sample {
            // targets = homepage + one content page + one listing page; references = one more page of the same
            // templates, fetched only so the theme shell can be found by diffing (they are not exported)
            let is_listing = |p: &str| re!(r"/(category|tag|author)/|/page/[0-9]+/?$").is_match(p);
            let content: Vec<String> = meta.keys().filter(|p| **p != base_path).cloned().collect();
            let from_sitemap: Vec<String> = sitemap_paths.iter().filter(|p| **p != base_path && p.starts_with(&base_path)).cloned().collect();
            let content_picks: Vec<String> = if !content.is_empty() { content.clone() } else { from_sitemap.iter().filter(|p| !is_listing(p)).cloned().collect() }.into_iter().take(2).collect();
            let cat_links: Vec<String> = terms["categories"].iter().filter_map(|c| site_path(&vstr(c.get("link")), &origin, &hosts)).collect();
            let mut listing_picks: Vec<String> = if !cat_links.is_empty() { cat_links } else { from_sitemap.iter().filter(|p| is_listing(p)).cloned().collect() }.into_iter().take(2).collect();
            if listing_picks.is_empty() && !content.is_empty() {
                listing_picks.push(format!("{}page/2/", base_path));
            }
            let targets: Vec<String> = [Some(base_path.clone()), content_picks.first().cloned(), listing_picks.first().cloned()].into_iter().flatten().collect();
            let refs: Vec<String> = [content_picks.get(1).cloned(), listing_picks.get(1).cloned()].into_iter().flatten().collect();
            logmsg!("sample: {} (refs: {})", targets.join(" , "), if refs.is_empty() { "none".to_string() } else { refs.join(" , ") });
            for p in targets.iter().chain(refs.iter()) {
                enq!(Some(p.clone()));
            }
            c.sample = Some((targets, refs));
        } else {
            enq!(Some(base_path.clone()));
            for p in meta.keys() {
                enq!(Some(p.clone()));
            }
            for p in &sitemap_paths {
                enq!(Some(p.clone()));
            }
            for u in survey["sitemapQueries"].as_array().cloned().unwrap_or_default() {
                enq_query!(query_path(&vstr(Some(&u)), &origin, &hosts));
            }
            for k in ["categories", "tags", "authors"] {
                for t in &terms[k] {
                    enq!(site_path(&vstr(t.get("link")), &origin, &hosts));
                }
            }
        }
        let _ = std::fs::create_dir_all(&ws.raw);
        let link_re = re!(r#"(?:href|src)=["']([^"'#]+)[^"']*["']"#);
        let mut done = 0;
        while !queue.is_empty() {
            let batch = std::mem::take(&mut queue);
            for chunk in batch.chunks(60) {
                let urls: Vec<String> = chunk
                    .iter()
                    .map(|p| {
                        let old = queries.get(p).cloned().unwrap_or_else(|| p.clone());
                        match old.split_once('?') {
                            Some((b, q)) => format!("{}{}?{}", origin, enc_path(b), q),
                            None => format!("{}{}", origin, enc_path(&old)),
                        }
                    })
                    .collect();
                let res = http_many(&urls, conc as usize, 3);
                for ((p, url), r) in chunk.iter().zip(urls.iter()).zip(res) {
                    let old = queries.get(p).cloned().unwrap_or_else(|| p.clone());
                    if r.status == 0 {
                        c.failures.push((old, json!("error")));
                        continue;
                    }
                    let final_path = site_path(&r.url, &origin, &hosts);
                    let final_q = query_path(&r.url, &origin, &hosts);
                    let final_old = match &final_q { Some(q) => Some(q.from.clone()), None => final_path.clone() };
                    if final_old.as_deref() != Some(old.as_str()) {
                        // e.g. ?p=12 → /hello-world/ on a site with pretty permalinks
                        c.redirects.push((old.clone(), final_old.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| r.url.clone()), 301));
                        if final_q.is_some() {
                            enq_query!(final_q);
                        } else {
                            enq!(final_path);
                        }
                        continue;
                    }
                    if !r.ok {
                        c.failures.push((old, json!(r.status)));
                        continue;
                    }
                    if !r.headers.get("content-type").map(|t| t.contains("text/html")).unwrap_or(false) {
                        continue;
                    }
                    let html = r.text();
                    let file = format!("{}.html", hash36(p));
                    write_bytes(&format!("{}/{}", ws.raw, file), &r.body);
                    c.pages.insert(p.clone(), file);
                    if !sample {
                        let raws: Vec<String> = link_re.captures_iter(&html).map(|m| m[1].replace("&amp;", "&")).collect();
                        for raw in raws {
                            if !raw.contains('?') {
                                enq!(site_path(&raw, url, &hosts));
                            } else if let Some(q) = query_path(&raw, url, &hosts) {
                                enq_query!(Some(q));
                            } else {
                                enq!(site_path(&raw, url, &hosts));
                            }
                        }
                    }
                    done += 1;
                    if done % 50 == 0 {
                        logmsg!("crawled {}, queued {}, seen {}", done, queue.len(), seen.len());
                    }
                }
            }
        }
        // a query the old site ignored (same main content as its base page) is not a page of its own: keep it as an
        // alias of the base page — a static host serves the base page for it anyway
        let main_text = |file: &str| -> String {
            let raw = std::fs::read(format!("{}/{}", ws.raw, file)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            let d = dom::parse(&raw);
            for n in dom::qsa(&d, "script, style, noscript, form") {
                dom::remove(&n);
            }
            // text plus image/link/embed targets (query strings dropped), so a page 2 with other images but the same
            // captions is not mistaken for page 1
            let mut refs: Vec<String> = vec![];
            let qre = re!(r"\?[^ \t\n\x0B\x0C\r,]*");
            for n in dom::qsa(&d, "img[src], img[data-src], source[srcset], a[href], iframe[src], video[src]") {
                for k in ["src", "data-src", "srcset", "href"] {
                    if dom::has_attr(&n, k) {
                        refs.push(qre.replace_all(&dom::attr(&n, k).unwrap_or_default(), "").into_owned());
                    }
                }
            }
            refs.sort();
            let refs: IndexSet<String> = refs.into_iter().collect();
            let t = dom::body(&d).map(|b| b.text_contents()).unwrap_or_default();
            format!("{}\n{}", php_trim(&collapse_unicode_ws(&t)), refs.into_iter().collect::<Vec<_>>().join("\n"))
        };
        for (to, from) in queries.clone() {
            let b = from.split('?').next().unwrap().to_string();
            let Some(fto) = c.pages.get(&to).cloned() else { continue };
            if let Some(fb) = c.pages.get(&b).cloned() {
                if main_text(&fto) == main_text(&fb) {
                    c.aliases.insert(from.clone(), b);
                    c.pages.shift_remove(&to);
                    queries.shift_remove(&to);
                }
            }
        }
        queries.retain(|to, _| c.pages.contains_key(to));
        c.queries = queries;
        c.truncated = truncated;
        if truncated > 0 {
            logmsg!("WARNING: crawl stopped at --max-pages {}: {} more URLs were found and NOT exported — rerun with a higher --max-pages", max, truncated);
        }
        write_json(&crawl_file, &c.to_json());
        crawl = Some(c);
    }
    let crawl = crawl.unwrap();
    let page_paths: Vec<String> = crawl.pages.keys().cloned().collect();
    logmsg!("crawl: {} pages ({} from query URLs), {} redirects, {} failures", page_paths.len(), crawl.queries.len(), crawl.redirects.len(), crawl.failures.len());

    // ---------- 3. Split every page into: head/foot fragments, theme shell, editable content ----------
    // query-string URLs → where they live on the static site (own page, base page, or redirect target)
    let query_old = crawl.queries.clone();
    let mut query_target: IndexMap<String, String> = IndexMap::new();
    for (to, from) in &query_old {
        query_target.insert(from.clone(), to.clone());
    }
    for (from, b) in &crawl.aliases {
        query_target.insert(from.clone(), b.clone());
    }
    for (from, to, _) in &crawl.redirects {
        if from.contains('?') && to.starts_with('/') {
            query_target.insert(from.clone(), to.clone());
        }
    }
    let mut ex = Ex {
        ws: &ws,
        origin: origin.clone(),
        hosts: hosts.clone(),
        meta: &meta,
        crawl: &crawl,
        query_old: query_old.clone(),
        query_target,
        noscripts: HashMap::new(),
        fragments: IndexMap::new(),
        assets,
    };
    let mut shells: IndexMap<String, (String, String, String)> = IndexMap::new();

    // group pages by template, find the content root of each template by diffing 3 spread-out samples
    let mut groups: IndexMap<String, Vec<String>> = IndexMap::new();
    for p in &page_paths {
        let raw = ex.read_raw(p);
        let cls = re!(r#"<body[^>]*class=["']([^"']*)["']"#).captures(&raw).map(|m| m[1].to_string()).unwrap_or_default();
        groups.entry(template_key(php_trim(&collapse_ascii_ws(&cls)))).or_default().push(p.clone());
    }
    let mut root_path: IndexMap<String, Option<Vec<Step>>> = IndexMap::new();
    for (k, ps) in &groups {
        if ps.len() < 2 {
            root_path.insert(k.clone(), None);
            continue;
        }
        let picks: IndexSet<String> = [ps[0].clone(), ps[ps.len() / 2].clone(), ps[ps.len() - 1].clone()].into_iter().collect();
        let s: Vec<Prepared> = picks.iter().map(|p| ex.prepare(p)).collect();
        let mut diffs = vec![];
        for i in 1..s.len() {
            let (b0, bi) = (dom::body(&s[0].doc).unwrap(), dom::body(&s[i].doc).unwrap());
            ex.diff_paths(&s[0].page_title, &b0, &s[i].page_title, &bi, &[], &mut diffs);
        }
        root_path.insert(k.clone(), if diffs.is_empty() { None } else { Some(lca(&diffs)) });
    }

    struct PageOut {
        p: Prepared,
        body: String,
        shell_id: Option<String>,
    }
    let refs: IndexSet<String> = crawl.sample.as_ref().map(|s| s.1.iter().cloned().collect()).unwrap_or_default();
    let mut pages: IndexMap<String, PageOut> = IndexMap::new();
    for (k, ps) in &groups {
        for p in ps {
            if refs.contains(p) {
                continue; // sample references only helped find the shell
            }
            let pp = ex.prepare(p);
            let doc = pp.doc.clone();
            let rp = root_path[k].clone().filter(|r| !r.is_empty()); // an empty path (= <body>) counts as none, like PHP
            let node = rp.and_then(|r| node_at(&doc, &r)).or_else(|| main_fallback(&doc));
            let Some(node) = node else {
                pages.insert(p.clone(), PageOut { p: pp, body: String::new(), shell_id: None });
                continue;
            };
            let body_el = dom::body(&doc);
            let mut shell_id = None;
            let mut body;
            if body_el.as_ref().map(|b| dom::same(b, &node)).unwrap_or(true) {
                body = dom::inner_html(&node);
            } else {
                body = dom::outer_html(&node);
                dom::replace_with_comment(&node, "WP2CF-CONTENT");
                let norm = ex.normalize(&dom::inner_html(body_el.as_ref().unwrap()), &pp.page_title);
                let (before, after) = match norm.split_once("<!--WP2CF-CONTENT-->") {
                    Some((b, a)) => (b.to_string(), a.to_string()),
                    None => (norm.clone(), String::new()),
                };
                let id = hash36(&format!("{}{}", before, after));
                if !shells.contains_key(&id) {
                    let u = ex.url_of_page(p);
                    ex.assets.collect(&format!("{}{}", before, after), Some(&u));
                    shells.insert(id.clone(), (before, after, p.clone()));
                }
                shell_id = Some(id);
            }
            body = relativize(&body, &hosts);
            let u = ex.url_of_page(p);
            ex.assets.collect(&body, Some(&u));
            pages.insert(p.clone(), PageOut { p: pp, body, shell_id });
        }
    }

    // ---------- 4. Write content ----------
    rrmdir(&format!("{}/pages", ws.content));
    // sample: links to pages that were not migrated go to the live site, so the demo has no dead links
    let migrated: IndexSet<String> = pages.keys().map(|p| { let t = p.trim_end_matches('/'); if t.is_empty() { "/".to_string() } else { t.to_string() } }).collect();
    let is_sample = crawl.sample.is_some();
    let to_origin = |html: String, assets: &Assets| -> String {
        if !is_sample {
            return html;
        }
        re!(r#"(href=["'])(/[^"'#?]*)"#)
            .replace_all(&html, |m: &regex::Captures| {
                if m[2].starts_with("//") {
                    return m[0].to_string(); // (?!/) in the PHP pattern
                }
                let d = rawurldecode_str(&m[2]);
                let t = d.trim_end_matches('/');
                let t = if t.is_empty() { "/" } else { t };
                if assets.is_asset(Some(&d)) || migrated.contains(t) {
                    m[0].to_string()
                } else {
                    format!("{}{}{}", &m[1], origin, &m[2])
                }
            })
            .into_owned()
    };
    for (_, sh) in shells.iter_mut() {
        sh.0 = to_origin(ex.restore_noscript(&sh.0), &ex.assets);
        sh.1 = to_origin(ex.restore_noscript(&sh.1), &ex.assets);
    }
    for (_, c) in pages.iter_mut() {
        c.body = to_origin(ex.restore_noscript(&c.body), &ex.assets);
        c.p.seo = ex.restore_noscript(&c.p.seo);
    }
    for (_, sh) in &shells {
        // noscript contents (e.g. <img> fallbacks) were hidden while collecting
        let u = ex.url_of_page(&sh.2);
        ex.assets.collect(&format!("{}{}", sh.0, sh.1), Some(&u));
    }
    for (p, c) in &pages {
        let u = ex.url_of_page(p);
        ex.assets.collect(&c.body, Some(&u));
    }
    let by_id = |list: &Vec<Value>| -> HashMap<String, String> { list.iter().map(|x| (vstr(x.get("id")), vstr(x.get("slug")))).collect() };
    let cat_by_id = by_id(&terms["categories"]);
    let tag_by_id = by_id(&terms["tags"]);
    let user_by_id = by_id(&terms["authors"]);
    // one file per page; build reads the permalink from the frontmatter, so a colliding name (/ and /index/, /a and /a/)
    // just gets a suffix instead of overwriting the other page
    let mut used: IndexSet<String> = IndexSet::new();
    let mut file_for = |p: &str| -> String {
        let t = p.trim_matches('/');
        let name = if t.is_empty() { "index".to_string() } else { t.to_string() };
        let mut tr = name.clone();
        let mut n = 2;
        while used.contains(&tr.to_ascii_lowercase()) {
            tr = format!("{}~{}", name, n);
            n += 1;
        }
        used.insert(tr.to_ascii_lowercase());
        format!("{}/pages/{}.html", ws.content, tr)
    };
    // per base page: old query string -> new location (build sends visitors of the old URL there)
    let mut aliases_by_base: IndexMap<String, IndexMap<String, String>> = IndexMap::new();
    for from in ex.query_target.keys() {
        let (b, key) = match from.split_once('?') { Some((b, k)) => (b.to_string(), k.to_string()), None => (from.clone(), String::new()) };
        if let Some(t) = ex.resolve_query(from) {
            if t != b {
                aliases_by_base.entry(b).or_default().insert(key, t);
            }
        }
    }
    let mut index: Vec<Value> = vec![];
    for (p, c) in &pages {
        let m = meta.get(p);
        let mf = |k: &str| m.and_then(|m| m.get(k));
        let slugs = |k: &str, by: &HashMap<String, String>| -> Value {
            if !truthy(mf(k)) {
                return Value::Null;
            }
            json!(mf(k).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|i| by.get(&vstr(Some(i))).cloned()).filter(|s| !s.is_empty()).collect::<Vec<_>>()).unwrap_or_default())
        };
        let kind = match m { Some(m) => vstr(m.get("type")), None => kind_of(&c.p.body_class).to_string() };
        let title = if !c.p.page_title.is_empty() { c.p.page_title.clone() } else { c.p.title.clone() };
        let gmt = |k: &str| -> Value { let v = vstr(mf(k)); if v.is_empty() || v == "0" { Value::Null } else { json!(format!("{}Z", v)) } };
        let date = gmt("date_gmt");
        let fm: Vec<(&str, Value)> = vec![
            ("permalink", json!(p)),
            ("kind", json!(kind)),
            ("title", json!(title)),
            ("id", mf("id").cloned().unwrap_or(Value::Null)),
            ("date", date.clone()),
            ("modified", gmt("modified_gmt")),
            ("author", if truthy(mf("author")) { user_by_id.get(&vstr(mf("author"))).map(|s| json!(s)).unwrap_or(Value::Null) } else { Value::Null }),
            ("categories", slugs("categories", &cat_by_id)),
            ("tags", slugs("tags", &tag_by_id)),
            ("excerpt", if truthy(mf("excerpt")) { json!(dom::text_of(&vstr(mf("excerpt").and_then(|e| e.get("rendered")))).chars().take(400).collect::<String>()) } else { Value::Null }),
            ("featuredImage", if truthy(mf("featured_media")) { media_by_id.get(&vstr(mf("featured_media"))).map(|x| json!(x.0)).unwrap_or(Value::Null) } else { Value::Null }),
            ("parent", if truthy(mf("parent")) { mf("parent").cloned().unwrap() } else { Value::Null }),
            ("menuOrder", if truthy(mf("menu_order")) { mf("menu_order").cloned().unwrap() } else { Value::Null }),
            ("forms", if c.p.forms.is_empty() { Value::Null } else { json!(c.p.forms) }),
            ("queryOf", query_old.get(p).map(|s| json!(s)).unwrap_or(Value::Null)), // this page was /base/?query on the old site
            ("queryAliases", aliases_by_base.get(p).map(|m| json!(m)).unwrap_or(Value::Null)),
            ("lang", json!(c.p.lang)),
            ("bodyClass", json!(c.p.body_class)),
            ("shell", json!(c.shell_id)),
            ("fullBody", if c.shell_id.is_none() { json!(true) } else { Value::Null }), // whole <body> exported (theme chrome included): build adds no shell
            ("head", json!(c.p.head)),
            ("foot", json!(c.p.foot)),
            ("seo", if c.p.seo.is_empty() { Value::Null } else { json!(c.p.seo) }), // raw: absolute URLs stay valid after DNS cutover
        ];
        let path = file_for(p);
        write_file(&path, &frontmatter(&fm, &c.body));
        index.push(json!({"permalink": p, "kind": kind, "title": title, "date": date, "forms": c.p.forms.len(), "shell": c.shell_id}));
    }
    let shells_json: serde_json::Map<String, Value> = shells.iter().map(|(k, (b, a, s))| (k.clone(), json!({"before": b, "after": a, "sample": s}))).collect();
    write_json(&format!("{}/shells.json", ws.data), &Value::Object(shells_json));
    write_json(&format!("{}/fragments.json", ws.data), &json!(ex.fragments));
    write_json(&format!("{}/taxonomies.json", ws.data), &json!(terms));
    write_json(
        &format!("{}/site.json", ws.data),
        &json!({"name": survey.get("name"), "description": survey.get("description"), "origin": origin, "lang": survey.get("lang"), "basePath": base_path, "exportedAt": gmdate_c(now_epoch())}),
    );
    index.sort_by(|x, y| vstr(x.get("permalink")).as_bytes().cmp(vstr(y.get("permalink")).as_bytes()));
    write_json(&format!("{}/migration/index.json", ws.root), &Value::Array(index.clone()));
    write_json(&format!("{}/migration/redirects.json", ws.root), &Value::Array(crawl.redirects.iter().map(|r| json!([r.0, r.1, r.2])).collect()));
    write_json(&format!("{}/migration/failures.json", ws.root), &Value::Array(crawl.failures.iter().map(|f| json!([f.0, f.1])).collect()));

    // ---------- 5. Assets ----------
    logmsg!("downloading assets ({} queued)…", ex.assets.queue.len());
    ex.assets.flush();
    write_json(&format!("{}/migration/assets.json", ws.root), &json!({"summary": ex.assets.summary(), "problems": ex.assets.problems()}));
    let mut kinds: IndexMap<String, i64> = IndexMap::new();
    for i in &index {
        *kinds.entry(vstr(i.get("kind"))).or_insert(0) += 1;
    }
    let result = json!({
        "pages": pages.len(), "kinds": kinds, "templates": groups.len(),
        "shells": shells.len(), "fragments": ex.fragments.len(),
        "redirects": crawl.redirects.len(), "failures": crawl.failures.len(),
        "queryPages": query_old.keys().filter(|p| pages.contains_key(*p)).count(),
        "crawlTruncated": crawl.truncated,
        "restItemsNotCrawled": if is_sample { 0 } else { meta.keys().filter(|p| !pages.contains_key(*p)).count() },
        "sample": crawl.sample.as_ref().map(|s| json!(s.0)).unwrap_or(Value::Null),
        "assets": ex.assets.summary(), "pagesWithForms": index.iter().filter(|i| i["forms"].as_u64().unwrap_or(0) > 0).count(),
    });
    write_json(&format!("{}/migration/export.json", ws.root), &result);
    println!("{}", json_encode(&result, &JsonOpts { pretty: true, unicode: false }));
    0
}
